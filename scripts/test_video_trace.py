import io
import unittest

from video_trace import HEADER, distribution, summarize


def source(rows):
    return io.StringIO(",".join(HEADER) + "\n" + rows)


class VideoTraceTests(unittest.TestCase):
    def test_frame_gaps_are_not_device_or_stream_differences(self):
        data = source(
            "0,Received,1,1,1,0,400,0\n"
            "1000,Received,2,1,1,0,400,0\n"
            "101000,Received,1,1,2,1000,300,0\n"
            "100000,Received,1,1,3,2000,300,0\n"
            "215000,Received,1,2,4,3000,400,7\n"
        )
        report = summarize(data)
        self.assertEqual(report["dropped_trace_rows"], 7)
        a = report["streams"]["1"]["stages"]["Received"]
        self.assertEqual(a["over_100ms"], 1)
        self.assertEqual(a["gaps_ms"]["p95"], 114)
        self.assertIsNone(report["streams"]["2"]["stages"]["Received"]["fps_over_span"])

    def test_warmup_is_applied_before_gap_calculation(self):
        data = source(
            "0,Queue,1,1,1,0,0,0\n"
            "1000000,Decoded,1,1,2,0,2500,0\n"
            "1001000,Decoded,1,1,3,0,7500,0\n"
            "2000000,Decoded,1,2,4,0,9999,0\n"
        )
        result = summarize(data, warmup=1, duration=1)["streams"]["1"]
        self.assertEqual(result["stages"]["Decoded"]["frames"], 2)
        self.assertEqual(result["timings_ms"]["decode"]["p95"], 7.5)
        self.assertNotIn("Presented", result["stages"])

    def test_actual_presentation_time_and_nearest_rank(self):
        data = source(
            "0,Presented,1,1,1,0,1000000,0\n"
            "25000,Presented,1,1,2,0,1016667,0\n"
        )
        result = summarize(data)["streams"]["1"]["stages"]["Presented"]
        self.assertEqual(result["gaps_ms"]["p50"], 16.667)
        self.assertIsNone(distribution([]))
        self.assertEqual(distribution(list(range(1000, 101000, 1000)))["p99"], 99)

    def test_match_only_within_a_stream_and_generation(self):
        data = source(
            "0,Route,7,0,0,0,1,0\n"
            "50,Route,7,0,0,0,2,0\n"
            "100,Submit,2,1,15,42,1,0\n"
            "101,InFlight,2,1,15,42,2,0\n"
            "1500,Output,2,2,0,42,10,0\n"
            "2100,Output,2,1,0,42,10,0\n"
            "2200,Queue,7,1,1,42,500,0\n"
            "2500,Route,7,0,0,0,4,0\n"
            "3000,Decision,5,1,0,25000,1200000,0\n"
        )
        streams = summarize(data, 0.000001, 2)["streams"]
        self.assertEqual(streams["7"]["capture_streams"], [2, 4])
        self.assertEqual(streams["7"]["peak_queue_bytes"], 500)
        self.assertEqual(streams["7"]["stages"]["Queue"]["fps_in_window"], 0.5)
        self.assertEqual(streams["5"]["abr_decisions"], {"congestion": 1})
        self.assertNotIn("submit_to_output", streams["2"]["timings_ms"])
        data.seek(0)
        streams = summarize(data)["streams"]
        self.assertEqual(streams["2"]["peak_in_flight"], 2)
        self.assertEqual(streams["2"]["timings_ms"]["submit_to_output"]["p50"], 2)

    def test_limit_gap_examples_and_keep_wire_identity(self):
        data = source("".join(f"{i * 110000},Received,1,5,{i},0,500,0\n" for i in range(31)))
        stats = summarize(data)["streams"]["1"]["stages"]["Received"]
        self.assertEqual(stats["over_100ms"], 30)
        self.assertEqual(len(stats["long_gap_examples"]), 16)
        self.assertEqual(stats["long_gap_examples"][0], {"segment": 5, "sequence": 1, "gap_ms": 110})

    def test_reject_truncated_or_unrelated_input(self):
        with self.assertRaises(ValueError):
            summarize(source("1,Decoded,1\n"))
        with self.assertRaises(ValueError):
            summarize(io.StringIO("other,columns\n"))


if __name__ == "__main__":
    unittest.main()
