# Native Docker startup and builds on fix/overall

Measured 2026-12-16 against `7179523` on an Apple M1 Pro with 16 GiB of RAM and macOS 27.2.1. The objective was to reduce cold startup and verified build elapsed time while preserving cache correctness, ownership checks and dynamic memory. This is local engineering evidence for the 3.2.2 worktree. The signed release remains on hold.

## Measurement

Both sides used release builds of the daemon, VMM and Linux ARM64 launch service from their respective sources, with Swift 6.4 and Rust 1.94.1. They used copies of the same local QA app shell, guest kernel, memory helpers, BuildKit seed and Docker clients. Host tools were ad hoc signed in private copies. Every case used its own profile and disk under ExternalSSD scratch. The standard compatibility runner reserved cleanup within a 15-second wall limit per engine and case. It verified child reaping, scratch removal and unchanged production state.

Five rounds alternated which variant ran first. Each round ran these cases sequentially in separate VMs using the default time budget.

```sh
python3 -B benchmarks/docker-compatibility.py --app "$isolated_app" \
  --case native-run --case buildx-bake --case docker-build-metadata \
  --case compose-build-metadata --case ubuntu-metadata \
  --case DC-061 --case container-lifecycle
```

The first two rows start at the native VM startup phase. Readiness includes API identity verification. The first-run total adds the CLI fixture through its exit check. The remaining timings start after startup. Bake exports a scratch build. Docker and Compose pull the mutable `alpine:3.20` tag and inspect the output label. The pinned Ubuntu case requests an amd64 cache-only build. Metadata is BuildKit's reported substep in 100 ms increments. It is already included in the corresponding build. The public network and upstream caches were uncontrolled. One extra anonymous HEAD to the Docker Hub v2 endpoint overlaps the first BuildKit token lookup in a cold pool. It uses a spare handle, has an 800 ms ceiling and supplies no authorization decision.

A separate five-round local workload used the same deadline and isolation. After the Alpine check in each new VM, the runner assembled a tar archive with `fixture_assets.write_archive` using the pinned `alpine/git` image in `benchmarks/compatibility/fixture_assets.py`. It measured `docker image load --quiet --input source.tar` and then twice ran `docker run --rm --pull=never --network=none --entrypoint=/bin/sh --workdir=/tmp 03f286375fb0 -ec 'git --version'`. The first invocation installed the guest layers for this image. The repeat used the installed image. Both had to report the same Git version. The timings exclude archive assembly.

## Median elapsed time in milliseconds

| Case | Baseline | Candidate | Change |
| --- | ---: | ---: | ---: |
| VM startup to fixture readiness | 2,553.40 | 2,172.20 | -14.9% |
| VM startup through first Alpine run | 2,588.28 | 2,198.79 | -15.0% |
| First Alpine run after readiness | 30.70 | 24.68 | -19.6% |
| Buildx Bake from scratch | 2,963.75 | 2,375.25 | -19.9% |
| Docker build with Alpine | 6,335.87 | 5,377.94 | -15.1% |
| Docker metadata step | 2,400.00 | 2,000.00 | -16.7% |
| Compose build with Alpine | 6,076.72 | 5,409.22 | -11.0% |
| Compose metadata step | 2,000.00 | 1,800.00 | -10.0% |
| Pinned amd64 Ubuntu build | 4,559.54 | 3,921.24 | -14.0% |
| Ubuntu metadata step | 1,700.00 | 1,600.00 | -5.9% |
| Four cache solves and builder lifecycle | 3,474.86 | 3,197.40 | -8.0% |
| Dedicated builder bootstrap | 2,317.50 | 1,909.90 | -17.6% |
| Cold cache solve | 252.90 | 252.50 | -0.2% |
| Unchanged rebuild | 153.60 | 153.50 | -0.1% |
| Source edit | 155.30 | 158.00 | +1.7% |
| Dependency edit | 160.00 | 155.50 | -2.8% |
| Builder removal | 192.60 | 148.30 | -23.0% |
| Container lifecycle | 224.00 | 191.94 | -14.3% |
| Load local Git image archive | 681.80 | 534.12 | -21.7% |
| First run of loaded Git image | 631.61 | 482.08 | -23.7% |
| Repeat run of loaded Git image | 23.32 | 22.19 | -4.8% |

The four-solve cache case includes setup, bootstrap, cold build, an unchanged rebuild, two edits, output checks and removal. The individual command medians are separate observations. An occasional roughly one-second delay appeared on both variants during exploratory runs. In one separately instrumented run the guest accepted the stream by 71 ms and returned data by 96 ms, while the client finished at 1,177 ms. In the five primary rounds, two candidate cold solves took about 1.31 s. The other three and all five baseline cold solves took 0.24–0.26 s. The median gain for the whole case came mainly from bootstrap. Repeat solves were close to baseline. No client retry or timeout was changed to mask the delay.

Five further pairs repeated only the cache case with the opposite starting order. Across ten pairs, median elapsed time for the whole case was 3.49 s on the baseline and 3.09 s on the candidate. Two of the 40 individual candidate solves exceeded one second, compared with zero of 40 on this baseline. The extra five candidate runs all completed without the delay. The cause of the outliers remains unconfirmed.

## Dynamic memory

Three additional fresh VMs per variant ran the same Alpine probe. RSS is the VM process resident set, sampled at fixed offsets from the start of each case. Every sample required enabled Core dynamic memory, a valid memory ledger, known guest availability and zero balloon reclaim failures. These short observations do not qualify long-duration idle or reclaim behavior.

| Case | Baseline | Candidate | Change |
| --- | ---: | ---: | ---: |
| VM RSS at 4s (MiB) | 158.84 | 150.09 | -5.5% |
| VM RSS at 6s (MiB) | 159.44 | 151.45 | -5.0% |
| VM RSS at 8s (MiB) | 159.17 | 151.52 | -4.8% |

The mixed-pressure fixture (`DC-034`) ran a database and a concurrent build, verified checksums and limits, recorded one eviction of the prepared slot and verified cleanup. Memory OOM (`DC-028`) and reservation/swap (`DC-029`) checks passed. The long-running `DC-033` and `DC-056` contracts exceed the agent limit.

## Coverage and limits

- Release builds passed for the Swift daemon, macOS VMM and ARM64 Linux guest. Bounded test runners recorded 483 Rust passes and four existing ignores, 123 Swift passes and one opt-in live-socket skip, and 51 Python passes.
- The runtime suite covered concurrent image ingest, cancellation and sibling builds, cache invalidation, Dockerfile recipes, build drivers, outputs, archive round trips, indexed image IDs and restart, filesystem metadata, volume copy-up and Compose. All 17 independent Compose targets in `FIX-008` passed in 9.75 s including cleanup.
- `DC-060` passed in 10.73 s with the prepared, pinned Git input. With the live pull included, three candidate runs hit the work deadline. The unprepared baseline also exhausted the work deadline and returned an image-pin conflict during fixture cleanup. All four private sessions were reaped within 15 seconds. The live-pull matrix remains unqualified.
- Clippy passed with the same diagnostics as the baseline. Per-file Rust formatting, Ruff and whitespace checks passed. Workspace-wide `cargo fmt --check` still flags the same seven files on both versions. Swift format lint with the repository's four-space indentation produced the same warning counts as the baseline.
- This change affects internal VM and Docker API behavior with no changed graphical surface. The evidence is CLI assertions, timings and telemetry. No signed release artifact was created or modified.

## Samples in run order

Values are milliseconds except the RSS rows. The table gives all samples from the primary five pairs, the separate local archive workload and the three memory pairs. No outliers were removed.

| Case | Baseline | Candidate |
| --- | --- | --- |
| VM startup to fixture readiness | 2573, 2594.3, 2553.4, 2543.8, 2521.1 | 2172.2, 2132.4, 2144, 2180.8, 2179.9 |
| VM startup through first Alpine run | 2606.9, 2625, 2588.28, 2571.19, 2547.62 | 2198.79, 2157.08, 2170.05, 2205.16, 2204.23 |
| First Alpine run after readiness | 33.9, 30.7, 34.88, 27.39, 26.52 | 26.59, 24.68, 26.05, 24.36, 24.33 |
| Buildx Bake from scratch | 2932.34, 2905.55, 3085.25, 2965.29, 2963.75 | 2328.11, 2389.97, 2375.25, 2355.88, 2446.86 |
| Docker build with Alpine | 7363, 6335.87, 6011.6, 6496.03, 6140.99 | 5517.65, 5345.16, 5377.94, 5278.35, 5739.68 |
| Docker metadata step | 3500, 2400, 2100, 2400, 2300 | 1900, 2000, 2000, 1900, 2000 |
| Compose build with Alpine | 6004.13, 5962.4, 6076.72, 6124.43, 6365.18 | 5409.22, 5282.84, 5473.48, 5295.72, 5430.51 |
| Compose metadata step | 1800, 1800, 2000, 2100, 2200 | 1800, 1700, 1800, 1700, 1800 |
| Pinned amd64 Ubuntu build | 4657.74, 4613.09, 4267.67, 4432.36, 4559.54 | 3727.14, 3921.24, 3985.78, 3904.08, 3967.4 |
| Ubuntu metadata step | 1900, 1700, 1500, 1600, 1700 | 1400, 1500, 1600, 1600, 1600 |
| Four cache solves and builder lifecycle | 3453.02, 3499.27, 3474.86, 3566.27, 3437.5 | 2939.4, 3197.4, 3165.69, 4050.66, 4063.88 |
| Dedicated builder bootstrap | 2331.4, 2302.4, 2317.5, 2380.8, 2287.9 | 1819.6, 2070.4, 2005.5, 1881.3, 1909.9 |
| Cold cache solve | 240.8, 243.3, 252.9, 260.7, 260.4 | 249.3, 241.7, 252.5, 1309, 1310 |
| Unchanged rebuild | 151.4, 154.6, 149.7, 155.1, 153.6 | 164.2, 151.2, 153.5, 150.5, 160.4 |
| Source edit | 155.3, 160.3, 159.4, 150.3, 155.1 | 158, 163.7, 155.1, 153.2, 164.1 |
| Dependency edit | 158.3, 177.4, 154, 166.6, 160 | 153.5, 162.1, 155.5, 155.1, 166.3 |
| Builder removal | 203.4, 175, 218.7, 180.3, 192.6 | 181.9, 146.3, 176.9, 148.3, 138.2 |
| Container lifecycle | 218.6, 219.98, 224, 228.62, 229.61 | 190.61, 196.06, 205.93, 175.61, 191.94 |
| Load local Git image archive | 626.98, 680.61, 687.95, 691.36, 681.8 | 539.37, 530.49, 534.12, 533.3, 538.04 |
| First run of loaded Git image | 631.61, 608.02, 641.97, 599.54, 667.67 | 519.93, 482.02, 477.31, 491.36, 482.08 |
| Repeat run of loaded Git image | 23.07, 22.12, 23.32, 23.37, 24.2 | 21.83, 22.19, 21.96, 22.88, 22.61 |
| VM RSS at 4s (MiB) | 158.84, 182.83, 157.67 | 150.09, 146.45, 159.3 |
| VM RSS at 6s (MiB) | 159.44, 176.19, 158.95 | 151.45, 146.69, 159.72 |
| VM RSS at 8s (MiB) | 159.12, 175.67, 159.17 | 151.52, 147.91, 157.05 |

## Local QA binary SHA-256

| Component | Baseline | Candidate |
| --- | --- | --- |
| Daemon | `e065f4270d1d00ad7fce566a9bbc1b193e3874c479711f18fbb3cb443bfdb293` | `6be34b70db41d0582014c9bf1a5bdfec821b52814f82779dfa24e5face96ac2b` |
| VMM | `068975e028f21d167aa3c129d52ed58ba819752e1a96c8f861c2457810a71da4` | `14e2d56c3de640da36e9c22843d755e71542e3c60db6947e0c21000f6c81eca4` |
| Guest | `19a58b5fb3ae1bc26313fd18459012eb54631999a1ed1df25e6c3b9c7bbf6f28` | `84128cd0a179a2540a05f18406c069d7a0e0f103041125c701ad703e3802bf1c` |
