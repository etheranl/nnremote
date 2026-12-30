#!/usr/bin/env python3
"""Summarize one or more NNREMOTE_VIDEO_TRACE files without comparing device clocks."""

import argparse
import csv
import json
import math
import sys
from collections import Counter, defaultdict
from pathlib import Path

HEADER = "local_us,stage,stream,segment,sequence,pts_us,value,dropped".split(",")
STAGES = (
    "Wgc", "Dxgi", "Submit", "Output", "Publish", "Queue", "Write", "Received",
    "Decoded", "Render", "Presented",
)
TIMINGS = {
    "Wake": "timer_wake_late", "Cadence": "submit_late",
    "Write": "queue_and_write", "Decoded": "decode",
}
DECISIONS = {0: "initial", 1: "congestion", 2: "queue_delay", 3: "ramp_up", 4: "stable"}


def distribution(values_us):
    """Nearest-rank percentiles. Missing observations are never counted as zero."""
    if not values_us:
        return None
    samples = sorted(values_us)
    return {
        name: round(samples[math.ceil(len(samples) * p / 100) - 1] / 1000, 3)
        for name, p in (("p50", 50), ("p95", 95), ("p99", 99), ("max", 100))
    }


def read_trace(file):
    reader = csv.DictReader(file)
    if reader.fieldnames != HEADER:
        raise ValueError("CSV 表头与 NNREMOTE_VIDEO_TRACE 不一致")
    for row in reader:
        try:
            if None in row or not row["stage"].isalpha():
                raise ValueError
            values = {k: int(v) for k, v in row.items() if k != "stage"}
            if min(values.values()) < 0:
                raise ValueError
        except (TypeError, ValueError, AttributeError) as error:
            raise ValueError(f"第 {reader.line_num} 行不是完整的数字记录") from error
        yield row["stage"], values


def matched_times(stages, start, stop, key):
    """Both events must belong to the same process, stream, generation and picture."""
    pending = {key(row): row["local_us"] for row in stages.get(start, [])}
    elapsed = []
    for row in stages.get(stop, []):
        stamp = pending.pop(key(row), None)
        if stamp is not None and row["local_us"] >= stamp:
            elapsed.append(row["local_us"] - stamp)
    return distribution(elapsed)


def summarize(file, warmup=0, duration=None):
    rows = list(read_trace(file))
    if not rows:
        raise ValueError("文件没有采样行")
    rows.sort(key=lambda row: row[1]["local_us"])
    first = next((r["local_us"] for s, r in rows if s in STAGES), rows[0][1]["local_us"])
    start = first + round(warmup * 1e6)
    end = None if duration is None else start + round(duration * 1e6)
    by_stream = defaultdict(lambda: defaultdict(list))
    # A subscription normally binds before warmup. Keep only its last binding
    # before the interval, followed by any in-interval reconfigurations.
    routes = defaultdict(list)
    for stage, row in rows:
        t = row["local_us"]
        if stage == "Route" and (end is None or t < end):
            ids = routes[row["stream"]]
            if t < start:
                ids.clear()
            ids.append(row["value"])
        if t >= start and (end is None or t < end):
            by_stream[row["stream"]][stage].append(row)
    if not by_stream:
        raise ValueError("所选时间段没有记录")
    result = {
        "dropped_trace_rows": max(row["dropped"] for _, row in rows),
        "recorded_span_s": round((rows[-1][1]["local_us"] - first) / 1e6, 6),
        "warmup_s": warmup,
        "requested_s": duration,
        "streams": {},
    }
    for stream, stages in sorted(by_stream.items()):
        summary = {}
        for stage in STAGES:
            if stage not in stages:
                continue
            selected = stages[stage]
            # A drawable reports the actual presentation time, distinct from callback time.
            field = "value" if stage == "Presented" else "local_us"
            stamps = sorted(r[field] for r in selected)
            intervals = [b - a for a, b in zip(stamps, stamps[1:])]
            span = stamps[-1] - stamps[0]
            summary[stage] = {
                "frames": len(stamps),
                "fps_in_window": round(len(stamps) / duration, 3) if duration else None,
                "span_s": round(span / 1e6, 6),
                "fps_over_span": round(len(intervals) * 1e6 / span, 3) if span else None,
                "gaps_ms": distribution(intervals),
                "over_100ms": sum(t > 100_000 for t in intervals),
                # Sequence markers are useful across machines. Wall clocks are not.
                "long_gap_examples": [
                    {"segment": r["segment"], "sequence": r["sequence"],
                     "gap_ms": round(delta / 1000, 3)}
                    for delta, r in zip(intervals, sorted(selected, key=lambda r: r[field])[1:])
                    if delta > 100_000
                ][:16],
            }
        timings = {
            name: distribution([r["value"] for r in stages[stage]])
            for stage, name in TIMINGS.items() if stage in stages
        }
        for name, start_stage, stop_stage, field in (
            ("submit_to_output", "Submit", "Output", "pts_us"),
            ("received_to_decoded", "Received", "Decoded", "sequence"),
            ("decoded_to_render", "Decoded", "Render", "sequence"),
        ):
            times = matched_times(stages, start_stage, stop_stage, lambda r: (r["segment"], r[field]))
            if times:
                timings[name] = times
        events = Counter({k: len(v) for k, v in stages.items() if k not in STAGES})
        if "Skipped" in stages:
            events["missed_beats"] = sum(r["value"] for r in stages["Skipped"])
        stream_report = {"stages": summary, "timings_ms": timings, "events": events}
        if stream in routes:
            stream_report["capture_streams"] = routes[stream]
        for stage, metric in (("Queue", "peak_queue_bytes"), ("InFlight", "peak_in_flight")):
            if stage in stages:
                stream_report[metric] = max(r["value"] for r in stages[stage])
        if "Decision" in stages:
            stream_report["abr_decisions"] = Counter(
                DECISIONS.get(r["segment"], "unknown") for r in stages["Decision"]
            )
        result["streams"][str(stream)] = stream_report
    return result


def main():
    parser = argparse.ArgumentParser(description="逐设备、逐流统计本地帧率、帧间隔与恢复事件")
    parser.add_argument("files", type=Path, nargs="+")
    parser.add_argument("--warmup", type=float, default=0, help="从第一个媒体事件起排除的秒数")
    parser.add_argument("--duration", type=float, help="分析窗口秒数，缺省分析到文件结束")
    args = parser.parse_args()
    if not math.isfinite(args.warmup) or args.warmup < 0:
        parser.error("预热时间必须是非负秒数")
    if args.duration is not None and (not math.isfinite(args.duration) or args.duration <= 0):
        parser.error("分析窗口必须大于零")
    results = []
    for path in args.files:
        try:
            with path.open(encoding="utf-8", newline="") as file:
                results.append({"name": path.name, **summarize(file, args.warmup, args.duration)})
        except (OSError, ValueError, csv.Error) as error:
            print(f"{path.name} 读取失败。{error}", file=sys.stderr)
            return 1
    print(json.dumps(results, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
