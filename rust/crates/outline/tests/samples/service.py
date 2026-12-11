"""Orders."""
import os
import typing as t
from decimal import Decimal
from . import sibling


# The base of the services.
class Base:
    pass


@dataclass
@register("orders")
class OrderService(Base, metaclass=Meta):
    """Handles orders.

    Finds, prices and cancels them.
    """

    limit = 3

    def __init__(self, repo):
        self.repo = repo

    @property
    def size(self) -> int:
        """How many orders."""
        def inner():
            return 1
        return inner()

    @staticmethod
    async def cancel(order_id: int, *, force: bool = False) -> bool:
        """Cancels an order."""
        return True

    class Options:
        pass


def top_level(a, b=2):
    # not a docstring
    return a + b


if t.TYPE_CHECKING:
    def only_for_types(): ...
