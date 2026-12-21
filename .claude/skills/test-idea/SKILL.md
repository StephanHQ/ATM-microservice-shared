---
name: test-idea
description: Tests in seconds whether a trading idea, signal, level, exit, filter, indicator or timeframe earns money after fees, and judges the entries of a finished backtest. Use it whenever Stephan asks "does X work", "can we try", "what if", "what else could we do", wants more profit from a strategy, or sends a video, article or chart with a trading rule. Also when he wants to see entries or trades on a chart, a page or an artifact, which takes 10 seconds here. Use it before any backtest in Rust.
effort: high
---

# Testing an idea fast

The rules are in [the playbook](../../../experiments/WORKFLOW.md). Read it once per chat, it is one page. This is the order of work:

1. **Look it up.** `python3 research/check.py` prints every question tested so far and the next free number. If one covers the new question, answer from it and stop.
2. **Collect.** Put all side questions and variants into one run: several ideas, or one idea that returns a dict of tables. Ask yourself first what the most is that could come out. If even that doesn't matter, say so.
3. **Write the idea** to `research/ideas/<name>.py`. Copy the shape of [sweeps.py](../../../research/ideas/sweeps.py), or of [cctr_candles.py](../../../research/ideas/cctr_candles.py) for reversal candles. The question and what you expect come first.
4. **Check it:** `python3 research/check.py <name>`. It saves the result with the version of the idea, so nothing has to be committed first.
5. **Answer at once:** verdict, the result in $ per $10,000 with its uncertainty, the reason in one sentence, and what follows from it. Five sentences are enough.
6. **Follow the verdict.** DEAD: stop, with all variants, also if the next variant looks tempting. NOT PROVEN: say what it would take to prove it. CANDIDATE: suggest a new chat that tries to break it, and only then a backtest in Rust.

## Showing the trades

`python3 research/chart.py <name> --picture` builds one page with all trades of an idea or a backtest, its options are in the playbook. Look at the picture before you show the page.

- **As an artifact:** one call of `publish_files` with the page as `index.html`, its own title and the icon `chart`. The template already follows the rules for artifacts.
- **Something missing?** Add it to [chart.py](../../../research/chart.py) or [chart.html](../../../research/chart.html) with a test, so every later page has it. Prices that only one idea needs are columns that start with `line `.
- **Careful with CCTR:** until the blind test (H031) is decided, don't show him pages of `run034` or `cctr_bricks`. They give away how trades ended on days the test needs.

## What costs time, and what to do instead

- **Building a page by hand.** Two chart pages took 55 of the 111 minutes of one chat. Use `chart.py`.
- **A new topic in a long chat.** Say in one sentence that a new chat would be faster. One with several topics had to be summarised four times, and files were read again each time.
- **Writing a simulator, candles or levels again.** They are all in `research/`, tested against slow calculations and against the Rust backtests. If a building block is missing, add it there with a test, so that the next idea has it.
- **Checking the engine again.** `research/test_research.py` does that. Check only the new file. Whether it looks into the future is tested on every run.
- **Reading long files.** [hypotheses.md](../../../experiments/hypotheses.md) has 11,000 words. Search for the number: `grep -n -A 25 "^### H026" experiments/hypotheses.md`.
- **Documents after every step.** The check adds the line to `experiments/results.csv`. Study, README and STRATEGY.md come once, at the end of the topic.
- **Waiting.** Run anything over two minutes in the background and go on.
- **Agents.** Stephan doesn't want any unless he asks for them.

## Judging a finished backtest

`python3 research/check.py run034` tells whether its entries know anything, and whether another exit or a filter would save them. Options: `--split 2021-12-09` (first day of the second part), `--hold "7 days"`.

## Commit

When Stephan asks for it, the idea file and `experiments/results.csv` go into one commit, named one by one. Other chats work in the same folder, so never `git add -A`, and leave changes alone that aren't yours.
