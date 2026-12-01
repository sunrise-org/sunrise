#!/usr/bin/env python3
"""Measure region writer fault outcomes against the pinned Java Edition server."""
import argparse
from concurrent.futures import ProcessPoolExecutor
from contextlib import ExitStack
from dataclasses import asdict
import errno
import hashlib
import itertools
import json
import multiprocessing
import os
from pathlib import Path
import platform
import selectors
import shutil
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from tools.region_writer_fault_cases import (
    ORACLE_FIELDS, PEER, SCHEMA, SECTOR, SENTINEL, SLOT, THRESHOLD, Operation, cases, declared_skips, event_kind, expand, fault_at,
    preserve_cuts, validate_baseline,
)
from tools.region_writer_fault_evidence import (
    byte_diff, clone, digest, evidence, frame, nbt, payloads, publish_provenance, seed, timestamps,
    verify_witnesses,
)

PARITY_MANUAL = "requires a Linux x86-64 child syscall tracer and the prepared server"
ORACLE = "VanillaRegionWriterFaultOracle"


def matching(events, kind, **fields):
    events = [event for event in events if event_kind(event) == kind
              and all(event.get(key) == value for key, value in fields.items())]
    if len(events) != 1:
        raise AssertionError(f"Expected one {kind} {fields}, got {events}")
    return events[0]


class Probe:
    def __init__(self, command, log, traced):
        self.plan = log.with_suffix(".plan.json")
        self.trace = log.with_suffix(".trace.jsonl") if traced else None
        self.error = log.with_suffix(".stderr").open("w")
        if traced:
            command = [sys.executable, str(ROOT / "tools/region_fault_trace.py"),
                       str(self.plan), str(self.trace), *command]
        self.process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        stderr=self.error, bufsize=0)
        self.selector = selectors.DefaultSelector()
        self.selector.register(self.process.stdout, selectors.EVENT_READ)
        self.buffer = b""
        self.trace_offset = 0
        self.closed = False

    def __enter__(self):
        return self

    def __exit__(self, kind, *_):
        if self.closed:
            return
        self.closed = True
        try:
            self.process.stdin.close()
            if kind and self.process.poll() is None:
                self.process.kill()
            code = self.process.wait(timeout=15)
            if not kind and code not in (0, 137):
                raise RuntimeError(f"probe exited {code}; see {self.error.name}")
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
            raise
        finally:
            self.selector.close()
            self.process.stdout.close()
            self.error.close()

    def events(self):
        if not self.trace:
            return []
        with self.trace.open() as stream:
            stream.seek(self.trace_offset)
            events = [json.loads(line) for line in stream]
            self.trace_offset = stream.tell()
        return events

    def step(self, step, action, directory, slot=SLOT, codec=3, timestamp=SENTINEL,
             source="-", output="-", mode="dsync", fault=None):
        if self.trace:
            self.plan.write_text(json.dumps(dict(step=step, directory=str(directory), fault=fault)))
        fields = (step, action, directory, slot, codec, timestamp, source, output, mode)
        self.process.stdin.write(("\t".join(map(str, fields)) + "\n").encode())
        announced = False
        while True:
            if b"\n" in self.buffer:
                line, self.buffer = self.buffer.split(b"\n", 1)
                if line == f"@step {step}".encode():
                    announced = True
                prefix = f"@result {step} ".encode()
                if line.startswith(prefix) and announced:
                    return line[len(prefix):].decode(), self.events()
                continue
            if not self.selector.select(timeout=20):
                raise TimeoutError(f"{step} timed out; see {self.error.name}")
            data = os.read(self.process.stdout.fileno(), 65536)
            if not data:
                code = self.process.wait(timeout=15)
                events = self.events()
                if (announced and code == 137 and events and
                        events[-1] == {"exit": -9, "injected_kill": True}):
                    return "killed", events
                raise RuntimeError(f"{step} exited {code}; see {self.error.name}")
            self.buffer += data


def commands(run, rust_probe):
    from tools import lab, oracle_harness, test_rust_parity

    lock, jars, libraries = test_rust_parity.verify_artifacts()
    classes, dependencies, _ = oracle_harness.compile_oracle(
        run, ORACLE, {"client": jars["server"]}, libraries, lock["minecraft"]["java_major"])
    logging = run / "log4j2-fixture.xml"
    logging.write_text(
        '<Configuration><Appenders><Console name="fixture" target="SYSTEM_ERR"/></Appenders>'
        '<Loggers><Root level="warn"><AppenderRef ref="fixture"/></Root></Loggers></Configuration>'
    )
    java = [
        "java", "-Dlog4j2.configurationFile=" + str(logging), "-Xmx128m", "-XX:+UseSerialGC", "-XX:ActiveProcessorCount=2", "-XX:+PerfDisableSharedMem", "-Djava.io.tmpdir=" + str(run),
        "-cp", str(classes) + os.pathsep + dependencies, "dev.sunriselab.parity." + ORACLE,
    ]
    return {"java": java, "rust": [str(rust_probe), "region_writer_fault_fixture"]}, {
        "minecraft": lock["minecraft"]["version"], "server_sha256": lab.digest(jars["server"], "sha256"),
        "java": subprocess.check_output(["java", "--version"], text=True).strip(),
    }


def control_run(command, root, payload, *, traced=True, selector=None, external=False, stream=False):
    root.mkdir()
    region = root / "region"
    region.mkdir()
    if external:
        (region / "c.5.0.mcc").write_bytes(nbt(80, 91))
    with Probe(command, root / "probe", traced) as probe:
        opened, _ = probe.step("open", "open", region)
        assert opened == "ok", opened
        fault = selector(region) if selector else None
        result, trace = probe.step("write", "stream" if stream else "write", region, source=payload, fault=fault)
        shutil.copytree(region, root / "returned")
        if result != "killed":
            probe.step("close", "close", region)
    return result, trace, root / "returned", region


def comparable_region(path, side):
    data = bytearray(path.read_bytes())
    if side == "java":
        del data[SECTOR + SLOT * 4:SECTOR + SLOT * 4 + 4]
    return data


def qualify(run, commands):
    controls = run / "controls"
    controls.mkdir()
    payload = controls / "inline.nbt"
    payload.write_bytes(nbt(100, 42))
    external = controls / "external.nbt"
    external.write_bytes(nbt(THRESHOLD + 1, 43))
    results = {}
    for side, command in commands.items():
        result, trace, snap, closed = control_run(command, controls / f"{side}-trace", payload)
        native, _, native_snap, native_closed = control_run(
            command, controls / f"{side}-native", payload, traced=False)
        assert result == native == "ok"
        for left, right in ((snap, native_snap), (closed, native_closed)):
            assert comparable_region(left / "r.0.0.mca", side) == comparable_region(right / "r.0.0.mca", side)
        if side == "java":
            _, _, _, public = control_run(command, controls / "java-stream", payload, stream=True)
            assert comparable_region(public / "r.0.0.mca", side) == comparable_region(closed / "r.0.0.mca", side)
        event = matching(trace, "frame")
        offset = event["offset"]
        results[side] = {"native_twin": "byte-identical except Java's wall-clock slot timestamp"}
        for effect, prefix in (("error", None), ("prefix-error", 17), ("short", 17), ("kill-prefix", 17)):
            def choose(_region):
                return fault_at(event, effect, prefix)
            outcome, events, snapshot, _ = control_run(command, controls / f"{side}-{effect}", payload,
                                                       selector=choose)
            injected, = [row for row in events if "fault" in row]
            data = (snapshot / "r.0.0.mca").read_bytes()
            expected = frame(payload.read_bytes())
            if effect == "error":
                assert injected["kernel"] == -errno.ENOSYS and injected["delivered"] == -errno.EIO
                assert outcome.startswith("error") and len(data) <= offset
            elif effect in {"prefix-error", "kill-prefix"}:
                assert injected["kernel"] == prefix and data[offset:] == expected[:prefix]
                if effect == "kill-prefix":
                    assert outcome == "killed" and injected["delivered"] is None
                else:
                    assert outcome.startswith("error") and injected["delivered"] == -errno.EIO
            else:
                assert outcome == "ok" and injected["kernel"] == injected["delivered"] == prefix
                retries = [row for row in events if row.get("offset") == offset + prefix and
                           row.get("call") in {"write", "pwrite"}]
                assert bool(retries) == (side == "rust")
                assert data[offset:offset + len(expected)] == (expected if retries else expected[:prefix])
            results[side][effect] = {"result": outcome, "disk_length": len(data), "event": injected}
    result, trace, _, _ = control_run(commands["java"], controls / "java-external", external, external=True)
    assert result == "ok"
    lookup = matching(trace, "lookup", file="c.5.0.mcc")
    unlink = matching(trace, "unlink", file="c.5.0.mcc")
    rename = matching(trace, "rename", destination="c.5.0.mcc")
    assert lookup["ordinal"] < unlink["ordinal"] < rename["ordinal"] and unlink["kernel"] == 0
    for label, event, expected in (("target-lookup", lookup, "ok"), ("rename-after-unlink", rename, "error")):
        def choose(_region):
            return fault_at(event, "error")
        outcome, events, snapshot, _ = control_run(commands["java"], controls / label, external,
                                                  external=True, selector=choose)
        unlinks = [row for row in events if event_kind(row) == "unlink" and row["file"] == "c.5.0.mcc"]
        canonical = snapshot / "c.5.0.mcc"
        assert outcome.startswith(expected)
        if label == "target-lookup":
            assert not unlinks and canonical.read_bytes() == external.read_bytes()
        else:
            assert len(unlinks) == 1 and unlinks[0]["kernel"] == 0 and not canonical.exists()
        results["java"][label] = {"result": outcome, "canonical_present": canonical.exists(), "events": events}
    (controls / "results.json").write_text(json.dumps(results, indent=2) + "\n")


class Workers:
    def __init__(self, root, commands):
        self.root = root
        self.commands = commands
        self.probes = {}
        self.serial = itertools.count()
        self.stack = ExitStack()

    def __enter__(self):
        self.root.mkdir()
        return self

    def __exit__(self, *exc):
        return self.stack.__exit__(*exc)

    def get(self, side, traced):
        key = (side, traced)
        worker = self.probes.get(key)
        if worker is None or worker.process.poll() is not None:
            if worker is not None:
                worker.__exit__(None, None, None)
            log = self.root / f"{side}-{next(self.serial):04}"
            worker = self.stack.enter_context(Probe(self.commands[side], log, traced))
            self.probes[key] = worker
        return worker


def run_writer(workers, side, case, matrix_row, root, original, inputs, java_stamps):
    root.mkdir()
    directory = root / "region"
    clone(original, directory)
    worker = workers.get(side, True)
    checkpoints, traces, results, stamps, intent, provenance = {}, {}, {}, {}, {}, {}
    temporary_order = {}
    mode = case.mode + ("-existing" if all(op.action == "clear" for op in case.operations) else "")
    codec = next((op.codec for op in case.operations if op.action == "write"), 3)
    fault = matrix_row["faults"].get(side)
    target = matrix_row["step"]
    ceiling = fault if fault and fault["effect"] == "ceiling" else None

    def step(name, operation, save=True):
        selected = fault if target == name else ceiling if name == "close" else None
        dest = root / (name + ".decoded") if operation.action == "cached" else "-"
        result, events = worker.step(name, operation.action, directory, slot=operation.slot,
                                     codec=operation.codec, source=inputs.get(operation.payload, "-"),
                                     output=dest, mode=mode,
                                     timestamp=java_stamps.get(name, SENTINEL), fault=selected)
        traces[name] = [event for event in events if "call" in event]
        for event in traces[name]:
            if (event["file"].endswith(".tmp") and event_kind(event) == "open" and
                    event["kernel"] is not None and event["kernel"] >= 0):
                temporary_order.setdefault(event["file"], len(temporary_order))
        if side == "java":
            stamps[name] = timestamps(events, operation.slot)
        pending_stamp = (java_stamps.get(name, SENTINEL)
                         if side == "rust" and operation.action in {"clear", "write"} else None)
        publish_provenance(traces[name], operation.slot, intent, provenance, pending_stamp)
        results[name] = result
        if save:
            snapshot = root / name
            clone(directory, snapshot)
            checkpoints[name] = evidence(snapshot, provenance, case.slots, temporary_order)
        return result

    def cached(name, slots):
        for slot in slots:
            step(f"cached-{name}-{slot}", Operation("cached", slot), save=False)

    operations = list(case.operations)
    if operations[0].action != "storage-clear":
        opened = step("open", Operation("open", codec=codec))
        if opened != "ok":
            return dict(results=results, trace=traces, snapshots=checkpoints, stamps=stamps)
    for index, operation in enumerate(operations, 1):
        name = f"op{index}"
        result = step(name, operation)
        if result == "killed":
            break
        if target == name or matrix_row["id"] in {"baseline", "no-fault"}:
            if operation.action not in {"storage-clear", "flush"}:
                cached(name, case.slots)
        if target != name or "suffix" not in matrix_row:
            continue
        suffix = matrix_row["suffix"]
        if suffix in {"reopen", "alias"}:
            step("intermediate-close", Operation("close"))
            step("reopen", Operation("open", codec=codec))
        if suffix == "alias":
            step("suffix-clear", Operation("clear", SLOT))
            step("suffix-fill", Operation("write", 6, "sibling"))
            step("suffix", Operation("write", 9, "new"))
        elif suffix in {"sibling", "reopen"}:
            step("suffix", Operation("write", 6 if operation.slot != 6 else 9, "sibling"))
        else:
            step("suffix", operation)
        cached("suffix", {operation.slot, 6, PEER})
    else:
        if operations[0].action != "storage-clear":
            if matrix_row["id"] != "no-fault":
                if step("flush", Operation("flush")) != "killed":
                    if step("sync", Operation("sync")) != "killed":
                        step("close", Operation("close"))
            else:
                # Observe the returned write before any close effects.
                step("close", Operation("close"), save=False)

    injected = [event for events in traces.values() for event in events if event.get("fault")]
    if fault and not injected:
        raise AssertionError(f"{case.name}: {matrix_row['id']} missed on {side}")
    if not ceiling and len(injected) != int(bool(fault)):
        raise AssertionError(f"{case.name}: {matrix_row['id']} injected {len(injected)} times on {side}")
    return dict(results=results, trace=traces, snapshots=checkpoints, stamps=stamps)


def observe(workers, side, case, snapshot, manifests, names):
    result = {}
    for slot in case.slots:
        path = snapshot.parent / f"{snapshot.name}-{side}-{slot}.decoded"
        if side == "java":
            directory = path.with_suffix(".copy")
            clone(snapshot, directory)
        else:
            directory = snapshot
        try:
            value, _ = workers.get(side, False).step("observe", "fresh", directory, slot=slot, output=path)
        finally:
            if side == "java":
                shutil.rmtree(directory)
        output = {"status": value}
        for field, artifact in (("decoded", path), ("stored", path.with_suffix(".stored"))):
            if not artifact.exists():
                continue
            raw = artifact.read_bytes()
            checksum = digest(raw)
            if field == "decoded":
                output["identity"] = names.get(checksum, "other")
            output[field] = dict(bytes=len(raw), sha256=checksum)
            blob = manifests / checksum
            if blob.exists():
                artifact.unlink()
            else:
                artifact.rename(blob)
        result[slot] = output
    return result


def logical(observation):
    status = observation["status"].split()
    return (status[0], status[1] if len(status) > 1 and status[0] in {"decoded", "decode-error"} else "",
            observation.get("decoded", {}).get("sha256"))


def summarize(observations):
    parts = []
    for slot, entry in observations.items():
        status = logical(entry)
        if status[:2] == ("decoded", "nbt"):
            meaning = entry.get("identity", "other")
        else:
            meaning = " ".join(filter(None, status[:2]))
        parts.append(f"{slot}={meaning}")
    return ", ".join(parts)


def comparison(readers):
    a = readers["java"]["java"]
    b = readers["rust"]["rust"]
    av = {slot: logical(entry) for slot, entry in a.items()}
    bv = {slot: logical(entry) for slot, entry in b.items()}
    valid = lambda value: value[1] == "nbt"
    java_only = [slot for slot in a if valid(av[slot]) and not valid(bv[slot])]
    rust_only = [slot for slot in a if valid(bv[slot]) and not valid(av[slot])]
    changed = [slot for slot in a if valid(av[slot]) and valid(bv[slot]) and av[slot] != bv[slot]]
    if java_only and rust_only:
        impact = f"both lose readable slots (Java {rust_only}, Sunrise {java_only})"
    elif java_only:
        impact = f"Sunrise loses readable slots {java_only}"
    elif rust_only:
        impact = f"Java loses readable slots {rust_only}"
    elif changed:
        impact = f"different readable records in {changed}"
    else:
        impact = "same readable records"
    return dict(differ=av != bv, impact=impact, java=summarize(a), rust=summarize(b))


def observed_row(workers, case, row, writers, root, blobs, names):
    names_by_step = list(dict.fromkeys(step for writer in writers.values() for step in writer["snapshots"]))
    row_output = {}
    for step in names_by_step:
        readers = {}
        for side, writer in writers.items():
            if step not in writer["snapshots"]:
                continue
            snapshot = root / side / step
            readers[side] = {reader: observe(workers, reader, case, snapshot, blobs, names)
                             for reader in writers}
        if len(readers) == 2:
            left = writers["java"]["snapshots"][step]
            right = writers["rust"]["snapshots"][step]
            differences = byte_diff(root / "java" / step, root / "rust" / step, left, right)
            row_output[step] = dict(readers=readers, physical_diff=differences, **comparison(readers))
        else:
            row_output[step] = dict(readers=readers)
    return row_output


def terminal_comparison(checkpoints):
    readers = {}
    for checkpoint in checkpoints.values():
        readers.update(checkpoint["readers"])
    return comparison(readers)


def comparable(writer, observations, side):
    signatures = {}
    for step, value in writer["snapshots"].items():
        readers = observations[step]["readers"][side]
        signatures[step] = dict(
            files=value["repeat"], temps=list(value["temporary"].values()),
            provenance={offset: item[0] for offset, item in value["timestamp_provenance"].items()},
            readers={reader: {slot: logical(read) for slot, read in observed.items()}
                     for reader, observed in readers.items()},
        )
    return signatures


def render_row(row):
    step = row["step"] or next(reversed(row["checkpoints"]))
    observation = row["checkpoints"][step]
    repercussion = observation.get("impact", "one side stopped before this checkpoint")
    disposition = "one-sided cut" if row["step"] and len(row["faults"]) == 1 else "matched"
    if row["logical_difference"] or row.get("terminal", {}).get("differ"):
        disposition = "divergence" if disposition == "matched" else "one-sided divergence"
    extra = []
    for name, point in row["checkpoints"].items():
        if name != step and "java" in point and point.get("differ"):
            extra.append(f"{name}: {point['impact']}")
    if extra:
        repercussion += "; " + "; ".join(extra)
    java = observation.get("java", "—")
    rust = observation.get("rust", "—")
    terminal = row.get("terminal")
    if terminal and (terminal["java"], terminal["rust"]) != (java, rust):
        repercussion += f"; final Java {terminal['java']}, Sunrise {terminal['rust']}"
    raw = "different" if any(point.get("physical_diff") for point in row["checkpoints"].values()) else "same"
    writer_results = row.get("writer_result_difference")
    returned = "—" if writer_results is None else "different" if writer_results else "same"
    return (f"| {row['id']} | {step} | {java} | {rust} | {disposition} | {repercussion} | "
            f"{raw} | {returned} | {'yes' if row['java_repeats'] else 'no'} | "
            f"[{row['case']}]({row['evidence']}) |")


TABLE_HEADER = (
    "| Condition | Checkpoint | Java reader on Java output | Sunrise reader on Sunrise output | "
    "Read comparison | Effect on readable records | Raw files | Operation results | Java repeats | Evidence |\n"
    "|---|---|---|---|---|---|---|---|---|---|\n"
)


def render_table(rows):
    parts = []
    for name, group in itertools.groupby(rows, key=lambda row: row["case"]):
        parts.extend((f"## {name}\n\n", TABLE_HEADER))
        parts.extend(render_row(row) + "\n" for row in group)
        parts.append("\n")
    return "".join(parts)


def write_json(path, data):
    path.write_text(json.dumps(data, indent=2) + "\n")


def matrix_shard(run, commands, selection, repeat, max_rows, inputs, names, index, completed, session, parent):
    blobs = run / "decoded"
    rows, expanded = [], []
    workers_path = run / f"workers-{session}-{index}"
    with Workers(workers_path, commands) as workers, (run / f"rows-{session}-{index}.jsonl").open("w") as stream:
        for case in selection:
            root = run / case.name
            root.mkdir(exist_ok=True)
            original = root / "seed"
            if not original.exists():
                seed(case, original, inputs)
            baseline_dir = root / "baseline"
            baseline_path = baseline_dir / "traces.json"
            if baseline_path.exists():
                baseline = json.loads(baseline_path.read_text())
            else:
                if baseline_dir.exists():
                    baseline_dir.rename(root / f"partial-baseline-{session}")
                baseline_dir.mkdir()
                baseline_row = dict(id="baseline", step=None, faults={})
                java = run_writer(workers, "java", case, baseline_row, baseline_dir / "java", original, inputs, {})
                rust = run_writer(workers, "rust", case, baseline_row, baseline_dir / "rust", original, inputs,
                                  java["stamps"])
                baseline = {"java": java["trace"], "rust": rust["trace"]}
                write_json(baseline_path, baseline)
            validate_baseline(case, baseline, candidate=parent is not None)
            variants = list(expand(case, baseline))
            if parent is not None:
                variants = list(preserve_cuts(case, parent[case.name]["variants"], variants, baseline))
            expanded.append(dict(
                case=asdict(case), seed=evidence(original, {}, case.slots), variants=variants,
                skips=declared_skips(case, baseline),
            ))
            for row in variants[:max_rows]:
                previous = completed.get(case.name, {}).get(row["id"])
                if previous and all(previous.get(key) == value for key, value in row.items()):
                    rows.append(previous)
                    continue
                row_root = root / row["id"].replace(":", "-")
                if row_root.exists():
                    row_root.rename(root / f"partial-{session}-{row_root.name}")
                row_root.mkdir()
                signatures = []
                for iteration in range(1, repeat + 1):
                    sample = row_root / str(iteration)
                    sample.mkdir()
                    java = run_writer(workers, "java", case, row, sample / "java", original, inputs, {})
                    rust = run_writer(workers, "rust", case, row, sample / "rust", original, inputs, java["stamps"])
                    if "removed_fault" in row:
                        trace = rust["trace"][row["step"]]
                        if (any(event["call"] == "seek" and event["offset"] == 0 for event in trace)
                                or rust["results"][row["step"]] != "ok"):
                            raise AssertionError(f"{case.name} did not complete without the removed header seek")
                    writers = {"java": java, "rust": rust}
                    checkpoints = observed_row(workers, case, row, writers, sample, blobs, names)
                    checks = verify_witnesses(case.name, row, sample, writers, original)
                    write_json(sample / "evidence.json",
                               dict(writers=writers, checkpoints=checkpoints, checks=checks))
                    signatures.append({side: comparable(writer, checkpoints, side)
                                       for side, writer in writers.items()})
                    if iteration == 1:
                        first = checkpoints
                        first_results = [{step: value.split()[0] for step, value in writer["results"].items()}
                                         for writer in writers.values()]
                terminal = terminal_comparison(first)
                result = {**row, "case": case.name, "checkpoints": first, "terminal": terminal,
                          "logical_difference": terminal["differ"] or
                          any(point.get("differ", False) for point in first.values()),
                          "writer_result_difference": first_results[0] != first_results[1],
                          "java_repeats": all(sig["java"] == signatures[0]["java"] for sig in signatures),
                          "rust_repeats": all(sig["rust"] == signatures[0]["rust"] for sig in signatures),
                          "evidence": str((row_root / "1/evidence.json").relative_to(run))}
                rows.append(result)
                print(json.dumps(result), file=stream, flush=True)
            print(f"{case.name}: {min(len(variants), max_rows or len(variants))} conditions", flush=True)
    return rows, expanded


def matrix(run, commands, selection, repeat, *, max_rows=None, jobs=1, parent=None):
    inputs, inputs_manifest = payloads(run / "payloads")
    (run / "decoded").mkdir(exist_ok=True)
    completed = {}
    for partial in sorted(run.glob("rows-*.jsonl")):
        for line in partial.read_text().splitlines(keepends=True):
            if not line.endswith("\n"):
                continue
            row = json.loads(line)
            samples = (run / row["evidence"]).parent.parent
            if all((samples / str(number) / "evidence.json").is_file() for number in range(1, repeat + 1)):
                completed.setdefault(row["case"], {})[row["id"]] = row
    session = time.time_ns()
    names = {detail["decoded"]: name for name, detail in inputs_manifest.items()}
    jobs = min(jobs, len(selection))
    shards = [selection[index::jobs] for index in range(jobs)]
    args = [(run, commands, shard, repeat, max_rows, inputs, names, index,
             {case.name: completed.get(case.name, {}) for case in shard}, session, parent)
            for index, shard in enumerate(shards)]
    if jobs == 1:
        results = [matrix_shard(*args[0])]
    else:
        with ProcessPoolExecutor(max_workers=jobs, mp_context=multiprocessing.get_context("fork")) as pool:
            futures = [pool.submit(matrix_shard, *parameters) for parameters in args]
            results = [future.result() for future in futures]
    order = {case.name: index for index, case in enumerate(selection)}
    rows = sorted((row for part, _ in results for row in part),
                  key=lambda row: order[row["case"]])
    for row in rows:
        row["terminal"] = terminal_comparison(row["checkpoints"])
        row["logical_difference"] |= row["terminal"]["differ"]
    expanded = sorted((case for _, part in results for case in part),
                      key=lambda case: order[case["case"]["name"]])
    write_json(run / "manifest.json", dict(schema=SCHEMA, cases=expanded, inputs=inputs_manifest))
    with (run / "rows.jsonl").open("w") as stream:
        for row in rows:
            print(json.dumps(row), file=stream)
    (run / "table.md").write_text(render_table(rows))
    write_json(run / "summary.json", dict(
        scenarios=len(rows), samples=repeat * len(rows),
        java_repeat=sum(row["java_repeats"] for row in rows),
        rust_repeat=sum(row["rust_repeats"] for row in rows),
        read_differences=sum(row["logical_difference"] for row in rows),
    ))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--rust-probe", type=Path, default=ROOT / "target/debug/examples/world_probe")
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--controls", action="store_true")
    group.add_argument("--matrix", action="store_true")
    group.add_argument("--case", choices=[case.name for case in cases()])
    parser.add_argument("--resume", type=Path, help="reuse completed rows in a stopped run directory")
    parser.add_argument("--parent-run", type=Path, help="preserve the saved parent manifest's fault conditions")
    parser.add_argument("--output-directory", type=Path, default=ROOT / ".local/region-writer-faults")
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument("--repeat", type=int, default=2)
    parser.add_argument("--max-rows", type=int, help=argparse.SUPPRESS)
    settings = parser.parse_args()
    if platform.system() != "Linux" or platform.machine() != "x86_64":
        parser.error("the region writer fault tracer requires Linux x86-64")
    if settings.jobs < 1:
        parser.error("jobs must be at least one")
    if settings.repeat < 2:
        parser.error("repeat must be at least two")
    directory = settings.output_directory.resolve()
    directory.mkdir(parents=True, exist_ok=True)
    probe = settings.rust_probe.resolve()
    with probe.open("rb") as stream:
        probe_sha = hashlib.file_digest(stream, "sha256").hexdigest()
    if settings.resume:
        run = settings.resume.resolve()
        if run.parent != directory or not run.is_dir() or not (run / "identities.json").is_file():
            parser.error("resume requires an existing local region writer fault run")
        recorded_sha = json.loads((run / "identities.json").read_text()).get("world_probe_sha256")
        if (recorded_sha or settings.parent_run) and recorded_sha != probe_sha:
            parser.error("resume requires the same pinned Rust probe")
        if (run / "controls").exists():
            (run / "controls").rename(run / f"controls-{time.time_ns()}")
    else:
        run = Path(tempfile.mkdtemp(prefix="run-", dir=directory))
    print(run, flush=True)
    start = time.monotonic()
    probes, identities = commands(run, probe)
    identities.update(
        world_probe_sha256=probe_sha,
        filesystem=subprocess.check_output(["stat", "-f", "-c", "%T", str(run)], text=True).strip(),
        platform=platform.platform(),
        head=subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip(),
        python=sys.version,
    )
    if settings.parent_run:
        parent_identity = json.loads((settings.parent_run / "identities.json").read_text())
        for field in ORACLE_FIELDS:
            if identities[field] != parent_identity[field]:
                parser.error(f"parent and candidate {field} differ")
    write_json(run / "identities.json", identities)
    qualify(run, probes)
    print("Both writers passed the syscall controls.", flush=True)
    if not settings.controls:
        selection = [case for case in cases() if settings.matrix or case.name == settings.case]
        parent = None
        if settings.parent_run:
            manifest = json.loads((settings.parent_run / "manifest.json").read_text())
            if manifest["schema"] != SCHEMA:
                parser.error("parent manifest schema differs")
            parent = {entry["case"]["name"]: entry for entry in manifest["cases"]}
            for case in selection:
                if json.loads(json.dumps(asdict(case))) != parent[case.name]["case"]:
                    parser.error(f"parent input definition differs for {case.name}")
        matrix(run, probes, selection, settings.repeat, max_rows=settings.max_rows,
               jobs=settings.jobs, parent=parent)
    print(f"Elapsed {time.monotonic() - start:.1f} seconds.", flush=True)


if __name__ == "__main__":
    main()
