"""Versioned synthetic Anvil region inputs and fault expansion."""
from dataclasses import dataclass
import errno

SCHEMA = 1
ORACLE_FIELDS = ("minecraft", "server_sha256", "java", "filesystem")
SECTOR = 4096
HEADER = 2 * SECTOR
THRESHOLD = 255 * SECTOR - 5
SLOT = 5
PEER = 12
SENTINEL = 0x12345678


@dataclass(frozen=True)
class Operation:
    action: str
    slot: int = SLOT
    payload: str = ""
    codec: int = 3


@dataclass(frozen=True)
class Case:
    name: str
    seed: str
    operations: tuple
    stale: bool = False
    mode: str = "dsync"
    witness: str = ""

    @property
    def slots(self):
        return tuple(sorted({PEER, SLOT, *(operation.slot for operation in self.operations)}))


def write(payload, slot=SLOT, codec=3):
    return Operation("write", slot, payload, codec)


def cases():
    small, inline, external = map(write, ("new", "inline-limit", "external-limit"))
    clear = Operation("clear")
    for seed in ("absent", "missing"):
        for result, operation in (("inline", small), ("external", external)):
            yield Case(f"{seed}-to-{result}", seed, (operation,))
            if seed == "absent":
                yield Case(f"{seed}-to-{result}-stale", seed, (operation,), stale=True)
    yield Case("inline-to-inline", "inline", (small,))
    yield Case("inline-to-inline-stale", "inline", (small,), stale=True)
    yield Case("inline-to-external", "inline-limit", (external,))
    yield Case("inline-to-external-stale", "inline-limit", (external,), stale=True)
    yield Case("external-to-inline", "external", (inline,))
    yield Case("external-to-small-inline", "external", (small,), witness="ceiling")
    yield Case("external-to-external", "external", (external,))
    yield Case("external-to-external-compressed", "deflate", (write("new-deflate", codec=2),))
    yield Case("external-to-external-mismatch", "external", (write("new-deflate", codec=2),))
    for seed in ("inline", "external", "absent"):
        yield Case(f"clear-{seed}", seed, (clear,))
        if seed != "external":
            yield Case(f"clear-{seed}-stale", seed, (clear,), stale=True)
    yield Case("clear-missing", "missing", (Operation("storage-clear"),))
    yield Case("ordered-batch", "batch",
               (small, write("sibling", 6), write("external-limit", 7), Operation("clear", 8)))
    yield Case("header-torn-offset", "torn-external", (small,), witness="torn")
    yield Case("header-torn-alias", "torn-peer", (small,), witness="alias")
    yield Case("unaligned-ordered-close", "unaligned", (Operation("flush"),), witness="pad")
    yield Case("buffered-header-and-force", "external", (small,), mode="buffered", witness="buffered")
    yield Case("external-stub-ceiling", "absent", (external,), witness="ceiling")


def event_kind(event):
    call, file = event["call"], event["file"]
    if call in {"write", "pwrite"} and file.endswith(".mca"):
        if event["offset"] == 0:
            return "header"
        return "pad" if event["requested"] == 1 else "frame"
    if call in {"write", "pwrite"}:
        return "stage"
    if call in {"fstatat", "stat", "lstat", "statx"}:
        return "lookup"
    if call in {"open", "openat"}:
        return "open"
    if call in {"unlink", "unlinkat"}:
        return "unlink"
    if call.startswith("rename"):
        return "rename"
    return call


def fault_at(event, effect, prefix=None, error=errno.EIO):
    return dict(
        ordinal=event["ordinal"], effect=effect, prefix=prefix, errno=error,
        selector={key: event[key] for key in
                  ("call", "file", "offset", "requested", "flags", "destination")
                  if key in event and not (key == "file" and event[key].endswith(".tmp"))},
        temporary=event.get("file", "").endswith(".tmp"),
    )


def classify(step, events):
    grouped = {}
    for event in events:
        file = event["file"]
        kind = event_kind(event)
        region = file.endswith(".mca")
        temp = file.endswith(".tmp")
        if kind == "open":
            if region:
                key = "region-open"
            else:
                key = "temp-payload-open" if "temp-create" in grouped else "temp-create"
        elif kind in {"read", "pread"} and region and step in {"open", "op1"}:
            key = "first-region-io"
        elif kind == "lookup" and not region:
            key = "source-lookup" if temp else "canonical-lookup"
        elif kind == "unlink" and event["kernel"] == 0 and not temp:
            key = "canonical-unlink"
        elif kind == "close":
            if region:
                key = "region-close"
            else:
                key = "temp-close" if "stage" in grouped else "temp-create-close"
        elif kind == "fsync":
            key = "region-force" if region else "stage-force"
        elif kind == "fdatasync":
            key = "data-force"
        elif kind == "seek" and event["offset"] == 0 and "frame" in grouped:
            key = "header-seek"
        elif kind in {"frame", "stage", "header", "rename", "pad", "truncate"}:
            key = "pad" if kind == "truncate" else kind
        elif kind == "seek" and step.startswith("op") and event["offset"] == 0:
            key = "header-seek"
        else:
            continue
        matches = grouped.setdefault(key, [])
        if key != "first-region-io" or not matches:
            matches.append(event)
    return grouped


def effects(kind, slot, seed):
    if kind == "region-open":
        return ("error", "kill-exit") if seed == "missing" else ("error",)
    if kind in {"first-region-io", "header-seek", "source-lookup", "canonical-lookup"}:
        return ("kill-entry",) if kind == "first-region-io" else ("error",)
    if kind in {"temp-create", "temp-payload-open"}:
        return ("error", "enospc", "kill-exit") if kind == "temp-create" else ("error", "enospc")
    if kind in {"temp-create-close", "temp-close", "region-close"}:
        return ("full-error",)
    if kind in {"stage-force", "region-force", "data-force"}:
        return ("error", "kill-entry", "kill-exit")
    if kind in {"frame", "stage"}:
        return ("error", "enospc", "kill-entry", "short:2", "prefix-error:2", "prefix-enospc:2",
                "kill-prefix:2", "kill-exit")
    if kind == "header":
        prefixes = (slot * 4 - 1, slot * 4 + 2, slot * 4 + 4, SECTOR + slot * 4 + 2)
        return ("error", "zero", "kill-entry", "full-error", "kill-exit",
                *(f"{effect}:{prefix}" for prefix in prefixes
                  for effect in ("prefix-error", "short", "kill-prefix")))
    if kind == "canonical-unlink":
        return ("error", "access", "disappear", "kill-exit")
    if kind == "rename":
        return ("error", "kill-exit")
    if kind == "pad":
        return ("error", "enospc")
    raise ValueError(kind)


def variants(effect):
    name, _, prefix = effect.partition(":")
    mapping = {"enospc": ("error", errno.ENOSPC),
               "prefix-enospc": ("prefix-error", errno.ENOSPC),
               "access": ("error", errno.EACCES)}
    action, error = mapping.get(name, (name, errno.EIO))
    return action, int(prefix) if prefix else None, error


def expand(case, baseline):
    """Pair each observed occurrence by role and keep unavailable sides explicit."""
    yield dict(id="no-fault", step=None, faults={})
    yield dict(id="ordered-close", step=None, faults={})
    steps = list(dict.fromkeys(step for steps in baseline.values() for step in steps))
    for step in steps:
        if step.startswith("cached"):
            continue
        classified = {side: classify(step, trace.get(step, ())) for side, trace in baseline.items()}
        kinds = sorted({kind for operations in classified.values() for kind in operations})
        slot = case.operations[int(step[2:]) - 1].slot if step.startswith("op") and step != "open" else SLOT
        for kind in kinds:
            for occurrence in range(max(len(ops.get(kind, ())) for ops in classified.values())):
                targets = {side: ops[kind][occurrence] for side, ops in classified.items()
                           if len(ops.get(kind, ())) > occurrence}
                if kind == "canonical-lookup" and all(e["kernel"] != 0 for e in targets.values()):
                    continue
                for effect in effects(kind, slot, case.seed):
                    fault = {}
                    for side, event in targets.items():
                        if (effect == "disappear" and side == "rust"
                                or effect == "kill-exit" and event["kernel"] < 0):
                            continue
                        action, prefix, error = variants(effect)
                        fault[side] = fault_at(event, action, prefix, error)
                    if fault:
                        yield dict(id=f"{step}-{kind}-{occurrence + 1}-{effect}", step=step, faults=fault)
        if step.startswith("op") and step != "open" and case.witness == "ceiling":
            frame = classified["java"]["frame"][0]
            limit = frame["offset"] + frame["requested"] + 16
            yield dict(id="file-size-ceiling", step=step, faults={
                side: {"effect": "ceiling", "limit": limit, "ordinal": 1, "optional": True}
                for side in baseline})
    if case.name == "clear-missing":
        return
    for step in steps:
        if step == "open" or not step.startswith("op"):
            continue
        operation = case.operations[int(step[2:]) - 1]
        if operation.action != "clear" and not operation.payload:
            continue
        by_side = {side: classify(step, steps.get(step, ())) for side, steps in baseline.items()}
        if operation.action == "clear":
            cuts = (("header", "error", "same"),)
        elif operation.payload.startswith(("external", "new-deflate")):
            cuts = tuple((kind, effect, suffix)
                         for kind, effect in (("header", "error"), ("header", "prefix-error:22"),
                                              ("header", "full-error"), ("stage", "error"), ("frame", "error"))
                         for suffix in ("same", "sibling", "reopen"))
        else:
            cuts = (("frame", "error", "sibling"), ("frame", "error", "reopen"))
        if case.witness == "alias":
            cuts = (*cuts, ("header", "prefix-error:22", "alias"))
        for kind, effect, suffix in cuts:
            targets = {side: ops[kind][0] for side, ops in by_side.items() if kind in ops}
            if not targets:
                continue
            yield dict(id=f"{step}-{kind}-{effect}-{suffix}", step=step, suffix=suffix,
                       faults={side: fault_at(event, *variants(effect)) for side, event in targets.items()})


def preserve_cuts(case, parent, variants, baseline):
    current = {row["id"]: row for row in variants}
    for old in parent:
        name, step = old["id"], old["step"]
        row = current.pop(name, None)
        writing = step is not None and step[2:].isdigit() and case.operations[int(step[2:]) - 1].action == "write"
        if row is None:
            grouped = classify(step, baseline["rust"].get(step, ()))
            if (not writing or name != f"{step}-header-seek-1-error" or set(old["faults"]) != {"rust"}
                    or old["faults"]["rust"]["selector"]["call"] != "seek" or "header-seek" in grouped
                    or [event["call"] for event in grouped.get("header", ())] != ["pwrite"]):
                raise AssertionError(f"{case.name} unexpectedly lost cut {name}")
            yield {**old, "faults": {}, "removed_fault": old["faults"]["rust"]}
            continue
        if (step != row["step"] or old.get("suffix") != row.get("suffix")
                or row["faults"].keys() != old["faults"].keys()):
            raise AssertionError(f"{case.name} changed cut {name}")
        for side, fault in row["faults"].items():
            previous = old["faults"][side]
            call = previous.get("selector", {}).get("call")
            expected = {key: value for key, value in previous.items() if key != "ordinal"}
            if side == "rust" and writing and call == "write" and (
                expected["selector"].get("offset") == 0
                and expected["selector"].get("file", "").endswith(".mca")
            ):
                expected["selector"] = {**expected["selector"], "call": "pwrite"}
            if {key: value for key, value in fault.items() if key != "ordinal"} != expected:
                raise AssertionError(f"{case.name} changed {side} fault effect or selector for {name}")
        yield row
    if current:
        raise AssertionError(f"{case.name} has new cuts to compare: {sorted(current)}")


def validate_baseline(case, baseline, candidate=False):
    """Refuse to expand an unrecognized provider path as if its calls were absent."""
    for side, trace in baseline.items():
        for index, operation in enumerate(case.operations, 1):
            step = f"op{index}"
            grouped = classify(step, trace[step])
            if operation.action == "write":
                needed = {"frame", "header"}
                external = operation.payload in {"external-limit", "new-deflate"}
                if external:
                    needed.update(("temp-create", "stage", "temp-close", "rename"))
                    if side == "java":
                        needed.update(("temp-create-close", "temp-payload-open",
                                       "source-lookup", "canonical-lookup"))
                    else:
                        needed.add("stage-force")
                if missing := needed - grouped.keys():
                    raise AssertionError(f"{case.name} {side} {step} missing calls: {sorted(missing)}")
                if side == "rust" and candidate:
                    if "header-seek" in grouped or grouped["header"][0]["call"] != "pwrite":
                        raise AssertionError(f"{case.name} {step} did not use a positioned header")
                if external and side == "rust":
                    staged = ("temp-create", "stage", "stage-force", "temp-close")
                    ordered = (*staged, "frame", "rename", "header") if candidate else (
                        *staged, "rename", "frame", "header")
                    ordinals = [grouped[key][0]["ordinal"] for key in ordered]
                    if ordinals != sorted(ordinals):
                        raise AssertionError(f"{case.name} Sunrise external write order changed: {ordinals}")
            if operation.action == "clear":
                present = case.seed not in {"missing", "absent"}
                if ("header" in grouped) != present:
                    raise AssertionError(f"{case.name} {side} unexpected clear trace")
        if case.witness == "pad" and "pad" not in classify("close", trace["close"]):
            raise AssertionError(f"{case.name} {side} did not extend the unaligned file")
        if "open" in trace and "region-open" not in classify("open", trace["open"]):
            raise AssertionError(f"{case.name} {side} did not open the region")


def declared_skips(case, baseline):
    skips = []
    for step, events in baseline["java"].items():
        if step.startswith("cached"):
            continue
        java = classify(step, events)
        rust = classify(step, baseline["rust"].get(step, ()))
        for side, missing in (("java", rust.keys() - java.keys()), ("rust", java.keys() - rust.keys())):
            for kind in sorted(missing):
                skips.append(dict(step=step, side=side, operation=kind,
                                  reason="No matching operation in this writer's no-fault trace."))
        for side, roles in (("java", java), ("rust", rust)):
            lookups = roles.get("canonical-lookup", ())
            if lookups and all(event["kernel"] == -errno.ENOENT for event in lookups):
                skips.append(dict(step=step, side=side, operation="canonical-lookup",
                                  reason="The canonical file was absent. The baseline records ENOENT."))
    return skips
