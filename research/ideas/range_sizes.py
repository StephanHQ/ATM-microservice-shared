"""H041: Does range trading pay in smaller and larger ranges, if a range is renewed once price has left it?

Predicted: no. In a small range the other side is closer, but the costs stay the same, so the smallest ranges lose
the most. The largest come closest to earning something, with too few trades to prove it.
"""

# The rules of range_trading.py, where one range mostly just gets wider and lasted up to 100 days. Stephan typically trades
# smaller ones, and wide ones only if they get updated at some point (2026-12-20). Both ways to do that are tried here.

import numpy as np

from ideas.range_trading import AFTER_A_BREAK, WITH_EVERY_SWING, trades

HOLD = "1 day"  # only 0.2 to 6 % of the trades last longer. With 7 days the check would never try to close after 4 hours
SIZES = 0.5, 1.0, 2.0, 4.0  # percent between two swings, so no new range is smaller than that


def find(market):
    ways = {"new after a close beyond": AFTER_A_BREAK, "always the last two swings": WITH_EVERY_SWING}
    return {
        f"from {size:g} %, {name}": trades(market, size, np.inf, way)  # swings can be days apart, so nothing is forgotten
        for name, way in ways.items()
        for size in SIZES
    }
