# Backtest jobs for agents

Only if Stephan asks for agents. Everything else is in [SKILL.md](SKILL.md).

## Compare rules — delegated to `bt-analyst`

For `/bt compare run_a run_b`:

1. Pre-flight: confirm both `experiments/exports/<run>/summary.json` files exist; if not, run `scripts/bt/bt.sh summarize <run>` for each missing one first (the analyst depends on those sidecars).
2. Invoke the `bt-analyst` subagent via the Agent tool with:
   - `runs = [<run_a>, <run_b>]`
   - `target = "<run_a>_vs_<run_b>.md"`
   - `mode = "compare"`
   - optional `hypothesis_id` if the user passed `--hypothesis HXXX`
3. Return the path the analyst wrote, plus its one-line verdict summary.

The analyst owns: table layout, bolding rows with `|Δ|/baseline > 0.05`, per-tier and per-direction breakdowns (suppressed if `match_pct < 95`), reproduction block, and the optional hypotheses.md state-transition proposal (which it does NOT auto-apply).

## Walk-forward rules — delegated to `bt-orchestrator` → `bt-analyst`

For `/bt walkfwd <config> [--allow-dirty]`:

1. Invoke `bt-orchestrator` with `mode=walkfwd config=<path>` (pass `--allow-dirty` through if the user passed it).
2. The orchestrator: derives the train/test config pair via `scripts/bt/derive_walkfwd_configs.sh`, runs them sequentially (legs don't parallelize on single Mac per WORKFLOW.md), finalizes + summarizes both, then chains into `bt-analyst` with `mode=walkfwd` and `target=<prefix>_walkfwd.md`.
3. The analyst computes `oos_ratio = test.calmar / train.calmar` and applies the verdict bands from [WORKFLOW.md](../../../experiments/WORKFLOW.md): ≥0.7 ✓ / 0.5–0.7 ⚠ / <0.5 ✗.
4. Return the analyst's verdict path + summary.

## Multi-asset rules — delegated to `bt-orchestrator` → `bt-analyst`

For `/bt multiasset <config> [--max-parallel N] [--limit N] [--allow-dirty]`:

1. Invoke `bt-orchestrator` with `mode=multiasset config=<path> --max-parallel N`.
2. The orchestrator: derives up to 6 per-asset configs via `scripts/bt/derive_asset_configs.sh` (skips assets whose `agg_meta` is missing — H002 is blocked on aggregator data), runs them via `scripts/bt/launch_parallel.sh` capped at N (hard ceiling 3), finalizes + summarizes each, then chains into `bt-analyst` with `mode=multiasset` and `target=<prefix>_multiasset.md`.
3. The analyst builds the cross-asset table with `expectancy_in_R = expectancy_usd / abs(avg_loser_usd)` for inverse-vs-linear comparability, applies the "≥3 of 6 with Calmar > 1.0" pass rule (denominator = tested, not total).
4. Return the analyst's verdict path + summary.

**One agent for the whole sweep**, not one per asset — the orchestrator owns the concurrency budget and the aggregate verdict.

## Verify-then-run — delegated to `zone-fib-verifier` then `bt-orchestrator`

For `/bt verify-and-run <config> [--n N] [--bars-window K]`:

1. Parse the base config's [data] section for `start_date`, `end_date`, `instrument_id`. Pull the strategy `label` from [strategy] (used to filter signals + match trade CSVs if they exist).
2. Pick the TR-bar interval label, e.g. `44x26` for `tick_trend=44.0, tick_reversal=26.0`.
3. Generate snapshots:
   ```
   cd <repo>/services/finplot_service && \
     REDIS_HOST=localhost REDIS_PORT=6379 \
     UI_STATE_FILE=/tmp/finplot_verify_<run_id>/_state.json \
     .venv/bin/python src/app.py --export-snapshots \
       --asset <instrument_id> \
       --interval <tr_label> \
       --date-from <start> --date-to <end> \
       --n <N or 8> \
       --bars-window <K or 300> \
       --output-dir /tmp/finplot_verify_<run_id> \
       --strategy <strategy_label>
   ```
   Run with `run_in_background: true` so the harness notifies you on completion.
4. Invoke the `zone-fib-verifier` subagent via the Agent tool with:
   - `snapshot_dir = /tmp/finplot_verify_<run_id>`
   - `config_path = <base config path>`
   - `verdict_path = cctr/verify/<config_stem>_<ts>.md`
5. Surface the verdict to the user:
   - If verdict is **fail** → stop, do not gate-ask. Surface the markdown path and a one-line summary.
   - If verdict is **uncertain** → ask the user via AskUserQuestion whether to proceed (option: "Yes, run anyway" / "No, stop and fix" / "Re-snapshot with different params").
   - If verdict is **confident-pass** → ask the user via AskUserQuestion for explicit go ("Proceed to backtest" / "Stop"). Do not auto-trigger — the user must approve.
6. On approval, invoke `/bt run <config>` (single-asset) or chain into the appropriate `bt-orchestrator` flow if the config is a walkfwd or multiasset base.
7. On any "stop" answer, exit cleanly with no further action.

**Important**: the snapshot exporter does NOT render level overlays (NPOC/UO/SP/VWAP/dOpen/pdVAH/pdVAL) today — those come from IndicatorWorker+MySQL which the exporter doesn't run. The verifier knows this and will not flag missing levels as bugs.

## Screenshot audit — delegated to `cctr-screenshot-auditor`

For `/bt audit-screenshots [--overwrite]`:

1. Invoke `cctr-screenshot-auditor`. It auto-discovers `cctr/IMG_*.jpg`, refuses if `cctr/annotations.json` already exists (unless `--overwrite`).
2. The auditor writes `cctr/annotations.json` (one record per image) and optionally `cctr/AUDIT_NOTES.md` (only if spec↔code drift candidates were found, cross-referenced against the gap table at the bottom of [docs/STRATEGY.md](../../../docs/STRATEGY.md)).
3. One-shot by design — do not loop. If the user adds new screenshots later, re-invoke with `--overwrite`.

---

## Delegation map

| Subcommand | Delegated to | Notes |
|---|---|---|
| `/bt compare <a> <b>` | `bt-analyst` (Agent tool) | requires `summary.json` sidecars first |
| `/bt walkfwd <config>` | `bt-orchestrator` → `bt-analyst` | sequential train+test; auto-chains analyst |
| `/bt multiasset <config>` | `bt-orchestrator` → `bt-analyst` | parallel-capped-at-3; auto-chains analyst |
| `/bt audit-screenshots` | `cctr-screenshot-auditor` (Agent tool) | one-shot; refuses to re-run |
| `/bt verify-and-run <config>` | `zone-fib-verifier` → user approval gate → `/bt run` or `bt-orchestrator` | snapshot export + audit + AskUserQuestion gate |

Disjoint roles:
- `bt-orchestrator` launches backtests, never edits `hypotheses.md`.
- `bt-analyst` writes markdown + proposes hypothesis transitions, never launches a backtest.
- `cctr-screenshot-auditor` only touches `cctr/`, never code or experiments.

## Helper scripts

Single-run + parsing logic lives in [scripts/bt/bt.sh](../../../scripts/bt/bt.sh) (subcommands: `run`, `finalize`, `status`, `next-run-id`, `summarize`).

Orchestration helpers used by `bt-orchestrator`:
- [scripts/bt/launch_parallel.sh](../../../scripts/bt/launch_parallel.sh) — N-way parallel runner with hard cap 3
- [scripts/bt/derive_walkfwd_configs.sh](../../../scripts/bt/derive_walkfwd_configs.sh) — split base config into train + test
- [scripts/bt/derive_asset_configs.sh](../../../scripts/bt/derive_asset_configs.sh) — derive per-asset configs (skips assets without catalog data)

The skill delegates to bash for I/O-heavy work (config derivation, CSV parsing, process management) and to subagents for judgment-heavy work (markdown drafting, verdict logic, hypothesis transitions, vision OCR).
