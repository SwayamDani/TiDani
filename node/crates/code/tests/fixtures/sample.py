"""Module docstring."""
import os
from typing import List

MAX_ITEMS = 10
lower_case = 3


def top_level(a: int, b: int = 2) -> int:
    """Adds two numbers."""
    def inner():
        return 1
    LOCAL_CONST = 5
    return a + b


@decorator
class Greeter(Base):
    """Greets people."""

    GREETING = "hello"

    def __init__(self, name):
        self.name = name

    @staticmethod
    def helper(x):
        return x

    class Nested:
        def deep(self):
            pass


async def fetch(url):
    return url
