"""Build synthetic Anvil seeds and retain physical and reader evidence."""
import hashlib
import itertools
import os
from pathlib import Path
import random
import shutil
import struct
import zlib

from tools.region_writer_fault_cases import HEADER, PEER, SECTOR, SENTINEL, SLOT, THRESHOLD

REGION = "r.0.0.mca"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def nbt(size, value, noise=False):
    prefix = b"\x0a\x00\x00\x07\x00\x01v" + struct.pack(">i", size - 12)
    data = (random.Random(value).randbytes(size - 13) if noise else bytes([value]) * (size - 13))
    return prefix + bytes([value]) + data + b"\0"


def frame(payload, codec=3):
    return struct.pack(">IB", len(payload) + 1, codec) + payload


def canonical(slot):
    return f"c.{slot % 32}.{slot // 32}.mcc"


def payloads(root):
    root.mkdir(exist_ok=True)
    specs = {
        "old": (96, 11), "new": (104, 42), "peer": (84, 80), "stale": (90, 91),
        "sibling": (110, 52), "orphan": (95, 101), "inline-limit": (THRESHOLD, 61),
        "external-limit": (THRESHOLD + 1, 62), "old-external": (THRESHOLD + 1, 63),
        "old-deflate": (THRESHOLD + 4096, 64), "new-deflate": (THRESHOLD + 4096, 65),
    }
    inputs, identities = {}, {}
    for name, (size, value) in specs.items():
        compressed = name.endswith("-deflate")
        decoded = nbt(size, value, compressed)
        raw = zlib.compress(decoded, level=0) if compressed else decoded
        path = root / name
        path.write_bytes(raw)
        inputs[name] = path
        identities[name] = dict(stored=digest(raw), decoded=digest(decoded), bytes=len(raw),
                                codec=2 if compressed else 3)
    return inputs, identities


def seed(case, region, inputs):
    region.mkdir()
    if case.seed == "missing":
        return
    data = bytearray(HEADER)

    def put(slot, start, name, codec=3):
        raw = inputs[name].read_bytes()
        external = len(raw) > THRESHOLD
        if external:
            (region / canonical(slot)).write_bytes(raw)
            raw = b""
        record = frame(raw, codec | (128 if external else 0))
        sectors = (len(record) + SECTOR - 1) // SECTOR
        struct.pack_into(">I", data, slot * 4, start << 8 | sectors)
        struct.pack_into(">I", data, SECTOR + slot * 4, SENTINEL)
        end = (start + sectors) * SECTOR
        if end > len(data):
            data.extend(bytes(end - len(data)))
        data[start * SECTOR:start * SECTOR + len(record)] = record

    put(PEER, 4 if case.seed == "torn-peer" else 2, "peer")
    if case.seed == "torn-peer":
        put(11, 2, "peer")
    if case.seed in {"inline", "batch"}:
        put(SLOT, 3, "old")
    if case.seed == "inline-limit":
        put(SLOT, 3, "inline-limit")
    if case.seed in {"external", "deflate"}:
        put(SLOT, 3, "old-deflate" if case.seed == "deflate" else "old-external",
            2 if case.seed == "deflate" else 3)
    if case.seed == "batch":
        put(7, 4, "inline-limit")
        put(8, 259, "old-external")
    if case.seed in {"torn-external", "torn-peer"}:
        put(SLOT, 0x0104, "old")
    if case.seed == "torn-external":
        data[4 * SECTOR:4 * SECTOR + 5] = struct.pack(">IB", SECTOR + 1, 131)
        (region / canonical(SLOT)).write_bytes(inputs["old-external"].read_bytes())
    if case.seed == "unaligned":
        del data[2 * SECTOR + 100:]
    if case.stale:
        (region / canonical(SLOT)).write_bytes(inputs["stale"].read_bytes())
    (region / canonical(20)).write_bytes(inputs["orphan"].read_bytes())
    (region / REGION).write_bytes(data)


def clone(source, destination):
    destination.mkdir()
    for path in source.iterdir():
        # On Linux copy_file_range can share extents, while leaving the snapshot independently writable.
        with path.open("rb") as src, (destination / path.name).open("wb") as dst:
            remaining = path.stat().st_size
            while remaining:
                count = os.copy_file_range(src.fileno(), dst.fileno(), remaining)
                if count == 0:
                    shutil.copyfileobj(src, dst)
                    break
                remaining -= count


def publish_provenance(events, slot, previous, provenance, pending_stamp=None):
    """Record the source of each timestamp byte that the kernel actually transferred."""
    if pending_stamp is not None:
        for event in events:
            # Sunrise updates its cached timestamp before seeking to write the header.
            if (event["call"] == "seek" and event["offset"] == 0
                    and event.get("fault") == "error" and event["delivered"] < 0):
                previous[slot] = (event["step"], pending_stamp.to_bytes(4, "big"))
    header = None
    for event in events:
        if "header" in event:
            header = bytes.fromhex(event["header"])
            previous[slot] = (event["step"], header[SECTOR + slot * 4:SECTOR + slot * 4 + 4])
        count = event.get("kernel")
        if (header is None or event.get("file") != REGION or event.get("call") not in {"write", "pwrite"}
                or count is None or count <= 0):
            continue
        first = event["offset"]
        for index, (step, stamp) in previous.items():
            start = SECTOR + index * 4
            if header[start:start + 4] != stamp:
                continue
            for offset in range(max(start, first), min(start + 4, first + count)):
                provenance[offset] = (step, header[offset])


def timestamps(events, slot):
    for event in events:
        if "header" in event:
            stamp = SECTOR + slot * 4
            return int(event["header"][stamp * 2:stamp * 2 + 8], 16)
    return SENTINEL


def evidence(snapshot, provenance, slots, temporary_order=None):
    files, repeat, temporary = {}, {}, {}
    region_path = snapshot / REGION
    data = region_path.read_bytes() if region_path.exists() else b""
    for path in sorted(snapshot.iterdir()):
        raw = path.read_bytes()
        files[path.name] = dict(bytes=len(raw), sha256=digest(raw))
        if path.name == REGION:
            normalized = bytearray(raw)
            for offset, (_, value) in provenance.items():
                if offset < len(normalized):
                    if normalized[offset] != value:
                        raise AssertionError(f"{path} byte {offset} differs from the traced header")
                    normalized[offset] = 0
            repeat[path.name] = digest(normalized)
        elif path.name.endswith(".tmp"):
            temporary[path.name] = digest(raw)
        else:
            repeat[path.name] = digest(raw)
    if temporary_order is not None:
        temporary = dict(sorted(temporary.items(), key=lambda pair: temporary_order[pair[0]]))
    slots_data = {}
    for slot in slots:
        offset_word = data[slot * 4:slot * 4 + 4]
        stamp = SECTOR + slot * 4
        sector, count = divmod(int.from_bytes(offset_word, "big"), 256)
        entry = dict(offset=offset_word.hex(), timestamp=data[stamp:stamp + 4].hex(),
                     sector=sector, sectors=count)
        start = sector * SECTOR
        if sector and len(data) >= start + 5:
            length, marker = struct.unpack_from(">IB", data, start)
            entry.update(length=length, codec=marker & 127, external=bool(marker & 128))
            if marker & 128:
                if canonical(slot) in files:
                    entry["payload"] = files[canonical(slot)]
            elif length:
                raw = data[start + 5:start + 4 + length]
                entry["payload"] = dict(bytes=len(raw), sha256=digest(raw))
        slots_data[slot] = entry
    return dict(files=files, short_header=min(len(data), HEADER),
                slots=slots_data, repeat=repeat, temporary=temporary,
                timestamp_provenance=provenance.copy())


def byte_diff(left, right, left_evidence, right_evidence):
    differences = {}
    def paths(root, observed):
        temps = list(observed["temporary"])
        return {(f"temp#{temps.index(name) + 1}" if name in temps else name): root / name
                for name in observed["files"]}
    a = paths(left, left_evidence)
    b = paths(right, right_evidence)
    for name in sorted(a.keys() | b.keys()):
        if name not in a or name not in b:
            differences[name] = {"missing": "java" if name not in a else "rust"}
            continue
        x, y = a[name].read_bytes(), b[name].read_bytes()
        if x == y:
            continue
        first = list(itertools.islice((i for i, (m, n) in enumerate(zip(x, y)) if m != n), 16))
        if len(x) != len(y) and len(first) < 16:
            first.append(min(len(x), len(y)))
        differences[name] = {"first_offsets": first, "bytes": [len(x), len(y)]}
    return differences


def header_bytes(directory):
    path = directory / REGION
    if not path.exists():
        return bytes(HEADER)
    with path.open("rb") as stream:
        return stream.read(HEADER).ljust(HEADER, b"\0")


def allocation(trace):
    for event in trace:
        if (event["file"] == REGION and event["call"] in {"write", "pwrite"} and
                event["offset"] >= HEADER and event["requested"] > 1):
            return event["offset"] // SECTOR
    return None


def first_fit(header, count, extra=()):
    used = {0, 1, *extra}
    for (word,) in struct.iter_unpack(">I", header[:SECTOR]):
        start, length = divmod(word, 256)
        used.update(range(start, start + length))
    start = 2
    while not used.isdisjoint(range(start, start + count)):
        start += 1
    return start


def verify_witnesses(case_name, row, row_root, writers, original):
    """Check the physical header cuts and the first-fit choices before rendering them."""
    checks = {}
    for side, writer in writers.items():
        root = row_root / side
        trace = writer["trace"]
        step = row["step"]
        if case_name == "ordered-batch" and row["id"] in {"no-fault", "ordered-close"}:
            starts = [allocation(trace[name]) for name in ("op1", "op2", "op3")]
            if starts != [260, 3, 261]:
                raise AssertionError(f"{case_name} {side} changed allocation: {starts}")
            checks[side] = {"batch_starts": starts}
        if not step or step not in trace or not step[2:].isdigit():
            continue
        before = original if step == "op1" else root / f"op{int(step[2:]) - 1}"
        previous = header_bytes(before)
        after = header_bytes(root / step)
        header = next((event for event in trace[step] if "header" in event), None)
        info = checks.setdefault(side, {})
        if header:
            outgoing = bytes.fromhex(header["header"])
            effect = header.get("fault")
            count = max(0, header["kernel"] or 0)
            if effect in {"prefix-error", "kill-prefix", "full-error", "kill-entry", "error", "zero"}:
                if after != outgoing[:count] + previous[count:]:
                    raise AssertionError(f"{case_name} {row['id']} {side} has an unexpected raw header")
                info["header_prefix_bytes"] = count
            if (case_name.startswith("header-torn-") and step == "op1" and
                    effect in {"prefix-error", "kill-prefix"} and count == SECTOR + SLOT * 4 + 2):
                index = SECTOR + SLOT * 4
                if previous[index:index + 2] == outgoing[index:index + 2] or (
                    previous[index + 2:index + 4] == outgoing[index + 2:index + 4]
                ):
                    raise AssertionError(f"{case_name} has a degenerate timestamp tear")
        if row.get("suffix") == "alias":
            starts = [allocation(trace[name]) for name in ("suffix-fill", "suffix")]
            if starts != [3, 4]:
                raise AssertionError(f"{case_name} {side} changed alias reuse: {starts}")
            info["alias_starts"] = starts
        if row.get("suffix") not in {"same", "sibling", "reopen"}:
            continue
        suffix = trace.get("suffix", [])
        start = allocation(suffix)
        if start is None:
            continue
        if row["suffix"] == "reopen":
            expected = first_fit(header_bytes(root / "reopen"), 1)
        else:
            extra = ()
            if "-header-" in row["id"] or side == "java":
                frame_event = next((event for event in trace[step] if event["file"] == REGION and
                                    event.get("offset", 0) >= HEADER and "requested" in event), None)
                count = ((frame_event["requested"] + SECTOR - 1) // SECTOR if frame_event else 1)
                reserved = first_fit(previous, count)
                extra = range(reserved, reserved + count)
            expected = first_fit(previous, 1, extra)
        if start != expected:
            raise AssertionError(f"{case_name} {row['id']} {side} used {start}, expected {expected}")
        info["suffix_start"] = start
    return checks
