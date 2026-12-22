"""Test-case registry and result recording."""

from __future__ import annotations

import time
from dataclasses import dataclass, field

CASES: list[dict] = []


def case(cid: str, area: str, title: str, steps: list[str], expected: str):
    def deco(fn):
        CASES.append(dict(id=cid, area=area, title=title, steps=steps, expected=expected, fn=fn))
        return fn
    return deco


@dataclass
class Result:
    checks: list[tuple[str, bool, str]] = field(default_factory=list)
    evidence: list[str] = field(default_factory=list)  # image paths
    notes: list[str] = field(default_factory=list)
    log_excerpt: str = ""
    status: str | None = None  # override: "LIMITATION" | "NOT RUN"
    t0: float = field(default_factory=time.time)

    def check(self, label: str, ok, detail="") -> bool:
        self.checks.append((label, bool(ok), str(detail)))
        return bool(ok)

    def note(self, text: str):
        self.notes.append(text)

    def final_status(self) -> str:
        if self.status:
            return self.status
        if not self.checks:
            return "NOT RUN"
        return "PASS" if all(ok for _, ok, _ in self.checks) else "FAIL"
