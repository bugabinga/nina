"""Native handles stay in the adapter; only explicit callbacks can act or read."""

from collections.abc import Callable
from dataclasses import dataclass


@dataclass
class Element:
    role: str
    name: str
    states: list[str]
    actions: dict[str, Callable[[], bool]]
    read: Callable[[], str] | None = None
    styles: Callable[[int], dict] | None = None

    def describe(self, path):
        return {
            "path": path,
            "role": self.role,
            "name": self.name,
            "states": self.states,
            "actions": list(self.actions),
            "readable": self.read is not None,
        }
