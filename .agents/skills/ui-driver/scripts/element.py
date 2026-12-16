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
    # Reads role, name, states and actions again on the same native handle. An action is
    # dispatched on a re-read, so a node that changed since it was observed is not acted on.
    refresh: Callable[[], "Element"] | None = None
    description: str | None = None
    selection_container: bool | None = None

    def describe(self, path):
        return {
            "path": path,
            "role": self.role,
            "name": self.name,
            "description": self.description,
            "states": self.states,
            "selection_container": self.selection_container,
            "actions": list(self.actions),
            "readable": self.read is not None,
            "refreshable": self.refresh is not None,
        }
