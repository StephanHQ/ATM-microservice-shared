# BTCUSD range sweep study preregistration

Recorded 16 December 2026, Dubai time, before building the discovery panel. Use the July research plan at `fcafbf3` and its correction on range episode identity.

## Windows

- Discovery runs from 2 October 2019 through 31 December 2024 UTC. Events need 240 subsequent minutes inside discovery. The 1 October 2019 tape may supply warmup.
- Holdout runs from 1 January through 15 June 2026 UTC. Access the raw holdout and compute its outcomes only after the discovery specification is frozen and the discovery gate passes. Its role is refutation.
- Exclude 2025 from discovery and holdout. The exchange's fill representation changed during that period.

## Census gate

Use the existing one-minute range strategy at 1% zigzag deviation and depth 10. Check emitted against detected totals and verify the census files against the counters. Audit timestamp alignment, episode labels, and actual boundaries on the sanity window before counting episodes over discovery. Group by `episode_seq` once both boundaries are present. Confirm that a narrowing creates an episode and outward revisions stay within it. Stop below 150 verified episodes.

## Discovery tests conditional on the census gate

Use close-labelled, right-closed bars from the engine. A bar can test only a level already held when it opened. Evaluate fading the sweep at the trigger bar's close, with the 1-minute OHLC path for the subsequent four hours. Keep same-bar reclaim and later reclaim as outcomes. Use no-sweep touches, no-reclaim sweeps, near misses, and randomly offset placebo levels as controls. Near misses must approach a real level from inside without touching it. The analysis must retain the approaching side, level age, pre-event volatility, and UTC hour for matching and diagnostic checks.

Report first-passage expectancy and signed forward returns at 5, 15, 30, 60, 120, and 240 minutes. Scale barriers by horizon volatility estimated from prior bars. Test stop and target distances of 0.5, 1.0, and 1.5 volatility units. For a forward bar that hits both barriers, score the stop first and report a best-case bound. Treat overlapping observations on one range as clustered. Report naïve and episode-clustered errors. Use a stationary time-block bootstrap with a mean block length of seven days and recompute the maximum statistic across horizons and barrier choices in every draw.

Require at least 500 distinct episodes per cell, a statistic above the 99th percentile of the bootstrap maximum, and at least three adjacent cells with positive effects. Keep fees for the subsequent strategy evaluation. If the real-minus-placebo contrast spans zero, record the result as a failure to establish level-specific predictive content. Keep the holdout sealed if the discovery gate fails.
