# CCTR Screenshot Audit — Spec ↔ Code Drift

> The screenshots named here (`IMG_8302.jpg` to `IMG_8323.jpg`) are Chart Champions' teaching slides. They belong to Chart Champions and aren't part of this public copy.

Based on the visual examples in `cctr/IMG_*.jpg` vs `docs/STRATEGY.md` "Hard Rules" + the Implementation-Status gap table at the bottom of STRATEGY.md.

These are *candidate* drift findings — confirm before acting. Most are already tracked in STRATEGY.md as known gaps; the audit confirms how often the trader's own teaching examples illustrate the spec rule that the code no longer enforces.

## Recurring drift themes

### 1. "No level → no trade" gate removed (Run10)

Spec rule (Hard Rules #1 + the "if no confluence" clause): a CCTR signal alone is not enough; either a level must be present, or the trader takes only bare CVD-Divergence + CCTR / SFP + close + CCTR. Code: outer `at_lv || confl || sfp.is_some() || !need_confl` gate plus `should_suppress_bare_level()` both removed in Run10.

Screenshots that illustrate this rule:

- **IMG_8303.jpg** — rules slide spells the rule out verbatim ("If no confluence, ie no level etc, then I will only take the trade I see either bullish or bearish CVD Divergence, or an SFP followed by a close below/above").
- **IMG_8307.jpg** — "fails to print significant CCTR signal -> no trade" + retest gives a "much cleaner CCTR" -> take trade. Spec discrimination between weak and clean CCTR is not encoded; current code fires on any bar matching the wick-rejection pattern.
- **IMG_8315.jpg** — "no CCTR Signal on 3rd drop -> no entry". The CCTR-bar gate itself IS enforced (matches), but the surrounding "if no level, only on CVD-div or SFP" qualifier is not.

Action: re-evaluate after H001 walk-forward + H004 (stripped-strategy) finish. STRATEGY.md already flags both as ❌ spec violations.

### 2. Liquidations as "best confluence" — not yet consumed

Spec calls large liquidations at level the **best confluence** (Hard Rules #13). Code does not consume liquidations (only 1 day of data file available; H013 deferred pending 6.5y purchase from Coinglass/Velo).

Screenshots that lean on liquidations as a primary reason to enter:

- **IMG_8308.jpg** — "Big liquidations followed by low volume" at $48,600 was a decisive read for the short.
- **IMG_8309.jpg** — "Exo shows large liquidations" listed alongside "Highs taken", "Bearish CVD", "Break in local MS" as the four reasons the trader prepared to short.

Action: H013 — acquire 6.5y liquidations dataset and wire into `Cctr::update` as an additional confluence/label.

### 3. OI behaviour nuance is collapsed to a single boolean

Spec distinguishes:
- "OI Up + price hardly moves" → trapped traders (fade direction OI moved)
- "OI Up + price down" → new shorts entering (confirms bearish CCTR)

Code: `bull_trap`/`bear_trap` is a single boolean on OI change %, with no joint price-movement state.

Screenshots that hinge on the distinction:

- **IMG_8305.jpg** — Bearish CCTR setup lists BOTH states (OI up + flat price = trapped longs on the way in; OI up + price down = new shorts as confirmation).
- **IMG_8317.jpg** — pdHigh long: "OI UP = New Shorts" used as bullish-confluence read because price was reclaiming the level (the OI-confirms-opposite-move case).

Action: encode the (OI_delta_sign × price_movement_sign) interaction explicitly. Cheap, only used for the label today, but if confluence is re-promoted to an entry gate this nuance matters.

### 4. Confluence used as label, not entry gate

Spec uses CVD/OI/Volume confluence as a real-time **gate** on whether to enter and whether to stay in. Code: all confluence signals are computed (`check_divergences`, `bullish_sfp`, `bull_absorption`, `bull_trap`, `vol_tracker`) but only used for the trade label.

Screenshots illustrating active confluence-driven decision-making:

- **IMG_8322.jpg** — "No CVD confirmation until IS3 Drop → wait. After TP1, CVD even more bearish → stay with the trade." The CVD read is what decides timing and trade management, not just the post-hoc label.

Action: open question, tied to drift theme #1 — depends on H001 / H004 results.

### 5. TP structure: spec 50/50, code Daily-tier 50/25/25

Spec: TP1 50% off, TP2 collapse remainder (two pieces). Code Daily-tier `.split() = (0.50, 0.25, 0.25)` (three pieces, 25% runner).

Screenshots:

- **IMG_8311.jpg** — "Trade Completed" shows the classic 2-leg exit (TP1 at ~5min ACR, then remainder collapsed at next TP). Trader does not describe a third 25% runner.

Action: worth A/B testing whether the 25% runner contributes positive net EV vs the spec-faithful 50/50. Already noted in STRATEGY.md top spec gaps #4.
