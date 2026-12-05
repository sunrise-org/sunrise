# Region writer fault parity

This manual harness applies the same record operations and seed files to the pinned Java Edition server jar and Sunrise's `world_probe`. It simulates one I/O fault per run and observes which records remain readable, what bytes each reader returns, and what each writer leaves on disk. Baseline divergences are measurements.

## Run locally

Use Linux x86-64 with `/proc`, a kernel that supports `PTRACE_GET_SYSCALL_INFO`, permission to trace a child process, Python 3.11 or newer, JDK 25 on `PATH`, and the pinned Minecraft artifacts prepared by `tools/lab.py`. Use a writable filesystem with room for the saved region snapshots. On the Sunrise development machine the commands are:

```sh
export PATH="$HOME/.local/jdk/jdk-25.0.5.1+2/bin:$PATH"
/home/umceko/hz-dev/hz cargo build --locked -p sunrise-world --example world_probe
python3 tools/test_region_writer_fault_parity.py --controls
python3 tools/test_region_writer_fault_parity.py --case header-torn-offset
python3 tools/test_region_writer_fault_parity.py --matrix --jobs 4
python3 -m unittest tests/test_region_writer_fault_parity.py
```

Use `--rust-probe` when the built executable is outside the default target directory. To continue an interrupted matrix with the same probe builds and inputs, pass `--resume` with the printed run directory. Each invocation qualifies the tracer before running scenarios. The controls check native and traced writes, a returned error, a real write prefix with both error and success results, and a stopped writer. They also verify the Java provider's existing-target lookup, unlink and rename sequence. Use `--repeat` to increase the sample count.

## Read the evidence

The command prints the path of its run directory under `.local/region-writer-faults/`. Start with `table.md` and `summary.json`. The expanded input manifest includes seed hashes, ordered operations, fault selectors and expected absent operations. Each row in `rows.jsonl` links to its evidence. The evidence gives the actual syscall, the bytes or other effect that reached the filesystem, and the result delivered to the writer. It also links each checkpoint to the unchanged region snapshot and to both independent readers' observations. Decoded streams and stored Rust payloads are content-addressed under `decoded/`.

The repeat check allows different wall-clock timestamps only for traced timestamp bytes that the kernel wrote. Literal timestamps and temporary names remain in the snapshots. Readable record differences are shown separately from file byte differences. An I/O error from a writer is distinct from what each reader can recover after that result.

The matrix exercises direct region file operations on the tested Linux filesystem and JDK. Windows sharing, lookup and deletion behavior, other filesystems and JDKs, and persistence after power loss remain unverified. The simulated size ceiling limits writes at a byte position. Cache eviction, multi-region flushes, and scheduled world saves are outside the direct writer test.
