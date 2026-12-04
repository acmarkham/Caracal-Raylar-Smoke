"""Produce the 32 kHz quad time-budget report from the saved hardware profile."""
import json
from pathlib import Path


def main():
    folder = Path("docs/audio/l4-buffers-20261204")
    name = "profile-sd2k-32000Hz-4ch"
    result = json.loads((folder / f"{name}-result.json").read_text())
    assert result["firmware_pass"] and len(result["stages"]) == 22
    stages = {s["stage"]: s for s in result["stages"]}
    names = {
        "capture_publish": "Capture checks, PCM statistics and publication",
        "flac_encode": "FLAC frame encoding (including bit packing and CRC)",
        "spatial_transform": "CRCL channel transform / quantization / Rice selection",
        "crcl_serialize": "CRCL serialization (including packing)",
        "flac_analysis": "FLAC predictor / Rice analysis",
        "filesystem_append": "Filesystem append polls, including card-readiness polling",
        "source_copy": "Recorder source-copy callback",
        "storage_buffer": "Stream-buffer copying",
        "filesystem_finalize": "Filesystem flush / close polls",
    }
    rows = []
    for key, label in names.items():
        s = stages[key]
        seconds = s["cycles"] / 80_000_000
        rows.append(dict(stage=key, description=label, cpu_equivalent_seconds=seconds,
                         percent_of_recording=seconds / 60 * 100,
                         ms_per_256_frame_block=seconds / 7500 * 1000,
                         maximum_span_or_poll_us=s["max_cycles"] / 80))
    rows.sort(key=lambda s: -s["cpu_equivalent_seconds"])
    (folder / "time-budget-32k-quad.json").write_text(json.dumps(rows, indent=2) + "\n")
    table = "\n".join(f"| {r['description']} | {r['cpu_equivalent_seconds']:.3f} s | {r['percent_of_recording']:.2f}% | {r['ms_per_256_frame_block']:.3f} ms |" for r in rows)
    parent = stages["reference_feed"]
    packing = stages["crcl_pack"]
    text = f"""# L4 32 kHz quad / 2 KiB stream buffers: CPU time budget

2026-12-04. Fresh one-minute hardware run, 80 MHz STM32L476RG,
MIC1 FLAC plus three CRCL v2 channels. Direct DFSDM hardware filtering;
laboratory clock with GPS tasks and the SD presence switch bypassed.
Codec settings, 256-frame blocks and 5120-scalar source retention are unchanged.

## Outcome and available budget

- Profiled mean CPU: **{result['cpu_mean_percent']:.1f}%**; peak approximately one-second window: **{result['cpu_peak_percent']:.1f}%**.
- Exactly 1,920,000 four-channel output frames / 60 seconds; **10 retention-loss frames were replaced with silence** (0.3125 ms, 0.000521% of the minute). This run **fails the zero-loss criterion**. DMA errors, DMA rejoins and DMA-silence counters are zero.
- Both audio files and syslog passed fresh-mount whole-file readback; logging counters are zero and stack guards pass.
- Maximum observed audio append: **{result['append_max_us']/1000:.3f} ms**.
- 256 frames arrive every **8 ms**; each 128-frame DMA bank spans **4 ms**.
- Profiled active work averages **{result['cpu_mean_percent']/100*8:.3f} ms per 8 ms block interval**.
  The earlier unprofiled run measured 86.5% mean / 87.9% peak, or approximately
  6.92 ms active per 8 ms, with zero lost/substituted frames in that earlier run.
  Instrumentation adds overhead and ambient sound/card conditions vary; the
  difference cannot all be attributed to probes. This profiled run demonstrates
  limited margin; use it to locate work, not as a successful recording qualification.

## Measured stages

Times below are DWT cycles / 80 MHz, accumulated during recording. The last
column amortizes each stage over 7500 codec blocks; it is not a worst-case
block execution time. Percentages are of the complete 60-second recording,
not percentages of the active CPU total.

| Measured region | CPU-equivalent time / minute | Recording-time share | Average per 256-frame interval |
| --- | ---: | ---: | ---: |
{table}

**These are inclusive regions, not an exclusive partition: do not sum the rows.**
Priority capture can preempt thread-mode codec/storage work and be included in
both DWT spans. Stage probes also incur overhead. Executor load counts the union
of executor activity once; it excludes bare IRQ entry/exit overhead. No exact
unattributed CPU remainder can be calculated by subtracting this table.

`reference_feed` is a parent region containing FLAC work and reference writes:
{parent['cycles']/80_000_000:.3f} CPU-equivalent seconds, {parent['cycles']/48_000_000:.2f}%.
It is intentionally omitted from the main table. Likewise, CRCL packing is a
child of serialization: {packing['cycles']/80_000_000:.3f} seconds,
{packing['cycles']/48_000_000:.2f}%; do not add it again.
Per-sample diagnostic stages are sampled at 1/32 and their raw totals are not
whole-stage estimates. CRCL CRC and reference SHA compression are inactive in
the current cheap CRCL profile. Zero SD-read/write probe totals mean those L4
adapter paths are not instrumented, not that storage costs zero CPU.

Capture's measured region starts after DMA ring reads complete. It includes
DFSDM status/epoch checks, sample statistics and AudioSource publication, but
not the complete DMA interrupt or ring-copy path. Logging, UI, timekeeping,
recorder orchestration and parts of storage/codec setup are not independently
attributed. Async stage cycle totals count individual future polls, excluding
time suspended awaiting I/O; their raw `wall_us` totals also include those waits.
The raw asynchronous `calls` counters count polls, not transactions.

## Optimization candidates for approval

1. **Capture diagnostics.** `quad_audio.rs` calculates full per-lane statistics
   on every bank, clears them on the next bank, and reports them once a minute.
   Consider calculating diagnostic statistics only for banks actually reported,
   while retaining all DMA, peripheral, continuity and timing checks every bank.
   The capture row includes essential publication work too: its entire cost
   cannot be claimed as potential savings.
2. **FLAC bitstream path.** Investigate its wide-integer bit writer and bitwise
   CRC16 loop. A narrow fast path and/or table-based CRC could preserve the
   encoded bytes. The existing probe combines encoding and CRC, so a finer
   diagnostic or isolated benchmark is needed before predicting savings.
3. **CRCL packing and capture/source copies.** Packing is already a child of
   serialization; examine its remaining work and repeated PCM handling after
   measuring the first two candidates. Preserve the current codec error bounds.
4. **SD tail latency.** Batching has reduced repeated polling, but a one-minute
   pass does not bound future card stalls. Keep CPU-throughput optimization
   separate from any proposed retention-buffer or storage-scheduling changes.

The loss counter does not establish the exact cause of the short gap. In
particular, the largest observed audio append alone does not explain all
consumer delays. An exclusive breakdown or precise gap attribution would need
additional instrumentation. The 10 silence frames are too few to materially
change the aggregate workload, so the stage totals remain useful for prioritizing.

No additional broad optimization was implemented. Each proposed broad change
needs the user's approval before implementation, followed by the same capture,
loss-counter and readback checks.

## Reproduction and artifacts

```powershell
rtk proxy python scripts/l4_buffer_case.py {name} --buffer 2048 --rate 32000 --channels 4 --profile
rtk proxy python scripts/l4_time_budget.py
```

- [Raw result, all CPU windows and all stage counters]({name}-result.json)
- [Live RTT log](evidence/{name}.log)
- [Runner record and frozen ELF hash](evidence/{name}.json)
- [Build identity]({name}-build.json)
- [Memory use]({name}-memory.json)
- [Computed time-budget rows](time-budget-32k-quad.json)
- [Previous unprofiled buffer comparison](README.md)

The board is left idle in the finite bench after closing and verifying all files.
"""
    (folder / "TIME-BUDGET-32K-QUAD.md").write_text(text, encoding="utf-8")
    print(table)


if __name__ == "__main__":
    main()
