#!/usr/bin/env python3
"""Check a region writer candidate against a saved fault matrix and pinned probes."""
import argparse
from collections import Counter, defaultdict
import csv
import errno
import hashlib
import json
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

from tools.region_writer_fault_cases import ORACLE_FIELDS, SLOT, cases
from tools.region_writer_fault_evidence import payloads, seed
from tools.test_region_writer_fault_parity import Workers, logical, run_writer, write_json

TARGETS = {"early-rename-stub-fault", "header-seek-only", "torn-offset-reader", "padded-stub-ceiling"}
FINE = {"external-force-only", "short-clear"}
DEFERRED = {"early-rename-header-fault", "rename-stop-order"}


def load(path):
    return json.loads(path.read_text())


def rows_by_key(run):
    rows = {}
    for line in (run / "rows.jsonl").read_text().splitlines():
        row = json.loads(line)
        key = row["case"], row["id"]
        if key in rows:
            raise AssertionError(f"duplicate matrix row {key}")
        rows[key] = row
    manifest = load(run / "manifest.json")
    planned = {(entry["case"]["name"], variant["id"]): variant
               for entry in manifest["cases"] for variant in entry["variants"]}
    if rows.keys() != planned.keys():
        raise AssertionError(f"matrix coverage differs: {rows.keys() ^ planned.keys()}")
    for key, row in rows.items():
        if any(row.get(field) != value for field, value in planned[key].items()):
            raise AssertionError(f"sample and manifest disagree for {key}")
        if not row["java_repeats"] or not row["rust_repeats"]:
            raise AssertionError(f"samples do not repeat for {key}")
    return rows, manifest


def reads(sample, writer):
    return {step: point["readers"][writer][writer]
            for step, point in sample["checkpoints"].items() if writer in point["readers"]}


def readable(entry):
    _, status, checksum = logical(entry)
    return checksum if status == "nbt" else None


def loses_payload(before, after, allowed):
    old, new = readable(before), readable(after)
    return old != new and ((old is not None and new is None) or (new is not None and new not in allowed))


def allowed_payloads(case, row, step, opening, inputs):
    allowed = defaultdict(set, {slot: {readable(entry)} for slot, entry in opening.items()})
    if step == "open":
        return allowed
    end = int(step[2:]) if step.startswith("op") and step[2:].isdigit() else len(case.operations)
    for operation in case.operations[:end]:
        if operation.payload:
            allowed[str(operation.slot)].add(inputs[operation.payload]["decoded"])
    if case.seed == "torn-external":
        allowed[str(SLOT)].add(inputs["old-external"]["decoded"])
    suffix = row.get("suffix")
    if suffix and step in {"suffix-fill", "suffix", "flush", "sync", "close"}:
        operation = case.operations[int(row["step"][2:]) - 1]
        if suffix in {"alias", "sibling", "reopen"}:
            slot = 6 if operation.slot != 6 else 9
            allowed[str(slot)].add(inputs["sibling"]["decoded"])
        if suffix == "alias" and step != "suffix-fill":
            allowed["9"].add(inputs["new"]["decoded"])
    return allowed


def checked_sample(run, row, number):
    path = (run / row["evidence"]).parent.parent / str(number) / "evidence.json"
    sample = load(path)
    if number == 1 and sample["checkpoints"] != row["checkpoints"]:
        raise AssertionError(f"first sample differs from the row manifest: {path}")
    if sample["writers"].keys() != {"java", "rust"}:
        raise AssertionError(f"sample is missing a writer: {path}")
    for side, writer in sample["writers"].items():
        fault = row["faults"].get(side)
        injected = [(step, event) for step, events in writer["trace"].items()
                    for event in events if event.get("fault")]
        if fault and fault["effect"] == "ceiling":
            if not any(step in {row["step"], "close"} and event["delivered"] == -errno.EFBIG
                       for step, event in injected):
                raise AssertionError(f"missing write ceiling: {path} ({side})")
        elif fault:
            if len(injected) != 1:
                raise AssertionError(f"missing or repeated injection: {path} ({side})")
            step, event = injected[0]
            if (step != row["step"] or event["ordinal"] != fault["ordinal"]
                    or event["fault"] != fault["effect"]
                    or (fault["prefix"] is not None and event["kernel"] != fault["prefix"])
                    or (fault["effect"] in {"error", "prefix-error", "full-error"}
                        and event["delivered"] != -fault["errno"])
                    or any(event.get(key) != value for key, value in fault["selector"].items())):
                raise AssertionError(f"wrong injection: {path} ({side})")
        elif injected:
            raise AssertionError(f"unexpected injection: {path} ({side})")
        if side == "rust" and row.get("removed_fault"):
            events = writer["trace"][row["step"]]
            if (any(event["call"] == "seek" and event["offset"] == 0 for event in events)
                    or not any(event["call"] == "pwrite" and "header" in event for event in events)
                    or writer["results"][row["step"]] != "ok"):
                raise AssertionError(f"removed header seek replay failed: {path}")
    return sample


def raw_signature(snapshot):
    return snapshot["repeat"], list(snapshot["temporary"].values())


def compare(parent, candidate, target_file):
    before, parent_manifest = rows_by_key(parent)
    after, candidate_manifest = rows_by_key(candidate)
    if len(before) != 1597 or before.keys() != after.keys():
        raise AssertionError(f"parent and candidate cuts differ: {before.keys() ^ after.keys()}")
    inputs = parent_manifest["inputs"]
    for field in ("schema", "inputs"):
        if parent_manifest[field] != candidate_manifest[field]:
            raise AssertionError(f"parent and candidate {field} differ")
    for prior, current in zip(parent_manifest["cases"], candidate_manifest["cases"], strict=True):
        if prior["case"] != current["case"] or prior["seed"] != current["seed"]:
            raise AssertionError(f"seed or write sequence changed for {prior['case']['name']}")
    lookup = {case.name: case for case in cases()}
    with target_file.open() as stream:
        targets = {(row["path"], row["fault_point"]): row for row in csv.DictReader(stream, delimiter="\t")}
    counts = Counter(entry["cause"] for entry in targets.values())
    if (len(targets) != 56 or not targets.keys() <= before.keys()
            or sum(counts[key] for key in TARGETS) != 22
            or sum(counts[key] for key in FINE) != 17 or sum(counts[key] for key in DEFERRED) != 17):
        raise AssertionError(f"unexpected target list: {counts}")
    opening = {case: before[case, "ordered-close"]["checkpoints"].get("open", {})
               .get("readers", {}).get("rust", {}).get("rust", {}) for case in lookup}
    report = dict(rows=len(before), samples=2 * len(before), checkpoints=0, fixed=[], fine=[],
                  deferred=[], protected_file_changes=[], changes=[], regressions=[], failures=[])
    for key, prior in before.items():
        case_name, name = key
        case = lookup[case_name]
        target = targets.get(key, {})
        cause = target.get("cause")
        changes, raw, returns, losses, target_losses = set(), set(), set(), set(), set()
        for number in (1, 2):
            old = checked_sample(parent, prior, number)
            new = checked_sample(candidate, after[key], number)
            parent_reads = reads(old, "rust")
            candidate_reads = reads(new, "rust")
            java_reads = reads(new, "java")
            old_java = reads(old, "java")
            if {step: {slot: logical(entry) for slot, entry in slots.items()}
                for step, slots in old_java.items()} != {
                step: {slot: logical(entry) for slot, entry in slots.items()} for step, slots in java_reads.items()
            }:
                raise AssertionError(f"{key} Java observations differ from the saved run")
            if parent_reads.keys() != candidate_reads.keys():
                raise AssertionError(f"{key} changed checkpoints: {parent_reads.keys() ^ candidate_reads.keys()}")
            for step, slots in parent_reads.items():
                latest = candidate_reads[step]
                if slots.keys() != latest.keys():
                    raise AssertionError(f"{key} {step} changed slots")
                report["checkpoints"] += 1
                allowed = allowed_payloads(case, prior, step, opening[case_name], inputs)
                for slot, entry in slots.items():
                    current = latest[slot]
                    if logical(entry) != logical(current):
                        changes.add((step, slot, label(entry), label(current)))
                    if loses_payload(entry, current, allowed[slot]):
                        losses.add((step, slot, label(entry), label(current)))
                    if cause in TARGETS and step in java_reads and slot in java_reads[step]:
                        java = java_reads[step][slot]
                        if readable(java) is not None and (readable(current) is None or
                            (readable(current) != readable(java) and readable(current) not in allowed[slot])):
                            target_losses.add((step, slot, label(java), label(current)))
                a = old["writers"]["rust"]["snapshots"][step]
                b = new["writers"]["rust"]["snapshots"][step]
                if raw_signature(a) != raw_signature(b):
                    raw.add(step)
            a, b = (sample["writers"]["rust"]["results"] for sample in (old, new))
            for step in a.keys() | b.keys():
                if step.startswith("cached-"):
                    continue
                if a.get(step, "").split()[:1] != b.get(step, "").split()[:1]:
                    returns.add(step)
        if changes or raw or returns:
            report["changes"].append(dict(key=key, reads=sorted(changes), files=sorted(raw), returns=sorted(returns)))
        if losses:
            report["regressions"].append(dict(key=key, reads=sorted(losses)))
        if cause in TARGETS:
            if target["checkpoint"] not in candidate_reads or target["checkpoint"] not in java_reads:
                raise AssertionError(f"{key} lacks the target checkpoint")
            if target_losses:
                report["failures"].append(dict(key=key, java_losses=sorted(target_losses)))
            else:
                report["fixed"].append(key)
        if cause in FINE or cause in DEFERRED:
            if raw:
                report["protected_file_changes"].append(dict(key=key, cause=cause, steps=sorted(raw)))
            if changes or returns:
                report["failures"].append(dict(key=key, changed_protected_reads=sorted(changes), returns=sorted(returns)))
            else:
                report["fine" if cause in FINE else "deferred"].append(key)
    return report


def label(entry):
    return entry["identity"] if readable(entry) is not None else " ".join(filter(None, logical(entry)[:2]))


def file_bytes(root):
    return {path.name: path.read_bytes() for path in root.iterdir()}


def success_and_ceiling(work, parent_probe, candidate_probe):
    work.mkdir()
    inputs, _ = payloads(work / "inputs")
    commands = {"parent": [str(parent_probe), "region_writer_fault_fixture"],
                "rust": [str(candidate_probe), "region_writer_fault_fixture"]}
    checked = 0
    with Workers(work / "workers", commands) as workers:
        for case in cases():
            root = work / case.name
            root.mkdir()
            original = root / "seed"
            seed(case, original, inputs)
            stamps = {f"op{index}": 0x22334400 + index for index in range(1, len(case.operations) + 1)}
            row = dict(id="ordered-close", step=None, faults={})
            parent = run_writer(workers, "parent", case, row, root / "parent", original, inputs, stamps)
            candidate = run_writer(workers, "rust", case, row, root / "rust", original, inputs, stamps)
            if parent["results"] != candidate["results"] or parent["snapshots"].keys() != candidate["snapshots"].keys():
                raise AssertionError(f"{case.name}: success results changed")
            forces = [{step: [(e["call"], e["file"]) for e in events
                              if e["call"] in {"fsync", "fdatasync"}]
                       for step, events in writer["trace"].items()} for writer in (parent, candidate)]
            if forces[0] != forces[1]:
                raise AssertionError(f"{case.name}: force calls changed")
            for step in parent["snapshots"]:
                if file_bytes(root / "parent" / step) != file_bytes(root / "rust" / step):
                    raise AssertionError(f"{case.name} {step}: successful file bytes changed")
                checked += 1
            if case.name == "external-stub-ceiling":
                verify_ceiling(workers, case, root, inputs, candidate["trace"])
    return checked


def verify_ceiling(workers, case, root, inputs, trace):
    frame_offset = next(event["offset"] for event in trace["op1"]
                        if event.get("requested") == 4096 and event["file"].endswith(".mca"))
    for available in (4, 5):
        row = dict(id=f"ceiling-{available}", step="op1", faults={
            "rust": dict(effect="ceiling", limit=frame_offset + available, ordinal=1, optional=True)})
        writer = run_writer(workers, "rust", case, row, root / row["id"], root / "seed", inputs, {})
        events = writer["trace"]["op1"]
        [retry] = [e for e in events if e["call"] == "pwrite" and e["offset"] == frame_offset
                   and e["requested"] == 5]
        stubs = [e for e in events if e["call"] == "pwrite" and e["offset"] == frame_offset + 4]
        renamed = any("destination" in e for e in events)
        header = any("header" in e for e in events)
        if available == 5:
            assert retry["kernel"] == 5 and renamed and header and writer["results"]["op1"] == "ok"
        else:
            assert retry["kernel"] == 4 and len(stubs) == 1 and stubs[0]["delivered"] == -errno.EFBIG
            assert not renamed and not header and writer["results"]["op1"].startswith("error")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("parent", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("targets", type=Path)
    parser.add_argument("--parent-probe", type=Path, required=True)
    parser.add_argument("--candidate-probe", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    runs = ((args.parent, args.parent_probe), (args.candidate, args.candidate_probe))
    identities = [load(run / "identities.json") for run, _ in runs]
    for field in ORACLE_FIELDS:
        if identities[0][field] != identities[1][field]:
            raise AssertionError(f"parent and candidate {field} differ")
    for (run, probe), identity in zip(runs, identities, strict=True):
        with probe.open("rb") as stream:
            sha = hashlib.file_digest(stream, "sha256").hexdigest()
        if sha != identity["world_probe_sha256"]:
            raise AssertionError(f"{probe} does not match the probe recorded by {run}")
    report = compare(args.parent, args.candidate, args.targets)
    write_json(args.report, report)
    report["success_checkpoints"] = success_and_ceiling(args.work.resolve(), args.parent_probe.resolve(),
                                                        args.candidate_probe.resolve())
    write_json(args.report, report)
    print({key: len(value) if isinstance(value, list) else value for key, value in report.items()})
    return int(bool(report["regressions"] or report["failures"]))


if __name__ == "__main__":
    sys.exit(main())
