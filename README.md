# zz Benchmarks

Latest 10 benchmark runs (newest first):

- [20261207-084230-931456c](results/20261207-084230-931456c.md)

# Benchmark Results

- **Date:** 2026-12-07 08:42:00 UTC
- **Commit:** `931456c`
- **Platform:** `Linux 7.0.0-1020-azure x86_64`
- **Runs per scenario:** 3 (median reported)
- **Fixture:** `express`, `lodash`, `zod`, `chalk`

| Package Manager | Cold Install | Warm Install |
| --- | ---: | ---: |
| zz | 311 ms | 29 ms |
| bun | 171 ms | 35 ms |
| pnpm | 937 ms | 621 ms |
| npm | 1710 ms | 679 ms |
| yarn | 1788 ms | 554 ms |
