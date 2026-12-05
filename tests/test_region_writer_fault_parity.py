import unittest

from tools.region_writer_fault_cases import Case, HEADER, SECTOR, cases, expand, write
from tools.region_writer_fault_evidence import publish_provenance
from tools.test_region_writer_fault_parity import comparison, render_table


def event(ordinal, call, file, **properties):
    return {"ordinal": ordinal, "call": call, "file": file, "kernel": 0, **properties}


class ExpansionTests(unittest.TestCase):
    def test_shared_header_cut_uses_each_writers_own_numbered_call(self):
        case = Case("test", "inline", (write("new"),))
        java = event(2, "pwrite", "r.0.0.mca", offset=0, requested=8192)
        rust = event(4, "write", "r.0.0.mca", offset=0, requested=8192)
        rows = list(expand(case, {"java": {"op1": [java]}, "rust": {"op1": [rust]}}))
        cut = next(row for row in rows if row["id"] == "op1-header-1-prefix-error:22")
        self.assertEqual(cut["faults"]["java"]["ordinal"], 2)
        self.assertEqual(cut["faults"]["rust"]["ordinal"], 4)
        self.assertEqual(cut["faults"]["rust"]["prefix"], 22)

    def test_no_double_mapping_of_java_temporary_payload_open(self):
        case = Case("external", "absent", (write("external-limit"),))
        j_create = event(1, "openat", "tmp17.tmp", flags=193)
        j_reopen = event(3, "openat", "tmp17.tmp", flags=65)
        r_open = event(1, "openat", ".c.5.0.mcc.tmp", flags=577)
        rows = {row["id"]: row for row in expand(
            case, {"java": {"op1": [j_create, j_reopen]}, "rust": {"op1": [r_open]}})}
        self.assertEqual(set(rows["op1-temp-create-1-error"]["faults"]), {"java", "rust"})
        self.assertEqual(set(rows["op1-temp-payload-open-1-error"]["faults"]), {"java"})
        self.assertNotIn("file", rows["op1-temp-payload-open-1-error"]["faults"]["java"]["selector"])

    def test_manifest_case_ids_are_unique(self):
        ids = [case.name for case in cases()]
        self.assertEqual(len(ids), len(set(ids)))


class TimestampTests(unittest.TestCase):
    def test_seek_failure_provenance_follows_cached_timestamp_into_later_header(self):
        intent, published = {}, {}
        stamp = 0x336699CC
        seek = {"step": "op1", "call": "seek", "offset": 0, "fault": "error", "delivered": -5}
        publish_provenance([seek], 5, intent, published, stamp)
        self.assertEqual(published, {})
        offset = SECTOR + 5 * 4
        header = bytearray(HEADER)
        header[offset:offset + 4] = stamp.to_bytes(4, "big")
        transfer = {"step": "op2", "file": "r.0.0.mca", "call": "write", "offset": 0,
                    "header": header.hex(), "kernel": HEADER}
        publish_provenance([transfer], 6, intent, published)
        self.assertEqual([published[offset + index] for index in range(4)],
                         [("op1", byte) for byte in stamp.to_bytes(4, "big")])


class RenderTests(unittest.TestCase):
    def test_render_marks_one_sided_divergence_and_lost_slot(self):
        readers = {
            "java": {"java": {5: {"status": "read-failure"}}},
            "rust": {"rust": {5: {"status": "decoded nbt codec=3", "identity": "old",
                                 "decoded": {"sha256": "exact"}}}},
        }
        result = comparison(readers)
        row = dict(case="test", id="rename", step="write", checkpoints={"write": result},
                   faults={"java": {}}, logical_difference=True, java_repeats=True,
                   evidence="test/rename/1/evidence.json")
        rendered = render_table([row])
        self.assertIn("5=read-failure | 5=old | one-sided divergence", rendered)
        self.assertIn("Java loses readable slots [5]", rendered)
        self.assertIn("[test](test/rename/1/evidence.json)", rendered)


if __name__ == "__main__":
    unittest.main()
