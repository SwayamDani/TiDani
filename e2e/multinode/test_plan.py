"""Offline checks of plan.py: python -m pytest multinode/test_plan.py (from e2e/)."""
from __future__ import annotations

import asyncio
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent))
from plan import rm_member_email, stage_plan, tmp_leftovers, with_tmpnode


class Fake:
    def __init__(self, listed, removable=True):
        self.calls, self.listed, self.removable = [], listed, removable

    def list_nodes(self):
        self.calls.append("list")
        return self.listed

    def remove(self, n):
        self.calls.append(f"remove {n}")
        return 200 if self.removable or n.endswith("new") else 404

    def stop(self, n):
        self.calls.append(f"stop {n}")

    def add(self, n, member):
        self.calls.append(f"add {n} {member}")


def run(fake, state, body):
    asyncio.run(with_tmpnode("tmpnode-new", fake, state, body))


def test_cleanup_before_add_and_remove_after():
    f = Fake([{"name": "tmpnode-old"}, {"name": "lifestyle-a"}])
    state = {"tmpnode-old": {"member": "member-a-100"}, "lifestyle-a": {"member": "m"}}

    async def body():
        f.calls.append("body")

    run(f, state, body)
    assert f.calls == ["list", "stop tmpnode-old", "remove tmpnode-old", "add tmpnode-new member-a-100", "body", "stop tmpnode-new", "remove tmpnode-new"]
    assert "removed" not in state["lifestyle-a"]


class ProfiledApi(Fake):
    """A fake API whose profiled count is the number of listed, profiled computers."""

    def __init__(self, listed):
        super().__init__(listed)
        self.base = 5  # profiled computers that are not temporary

    def profiled(self):
        return self.base + len(self.listed)

    def remove(self, n):
        self.listed = [x for x in self.listed if x["name"] != n]
        return super().remove(n)

    def add(self, n, member):
        self.listed = [*self.listed, {"name": n}]
        super().add(n, member)


def test_baseline_is_taken_after_leftovers_are_removed():
    """An interrupted run left a profiled tmpnode: the removal check compares with the count after cleanup."""
    api = ProfiledApi([{"name": "tmpnode-old"}])
    state = {"tmpnode-old": {"member": "m"}}
    seen = {}
    stale = api.profiled()  # what a baseline taken before the cleanup would be: 6

    async def body():
        seen["with_new"] = api.profiled()
        api.remove("tmpnode-new")  # the removal under test
        seen["after"] = api.profiled()

    asyncio.run(with_tmpnode("tmpnode-new", api, state, body, after_cleanup=lambda: seen.update(before=api.profiled())))
    assert stale == 6 and seen["before"] == 5
    assert seen["with_new"] == seen["before"] + 1
    assert seen["after"] == seen["before"]  # passes with the post-cleanup baseline
    assert seen["after"] != stale  # the old baseline would have failed the check
    # the hook ran between the cleanup and the add
    assert api.calls.index("remove tmpnode-old") < api.calls.index("add tmpnode-new m")


def test_no_hook_is_fine():
    run(Fake([]), {}, lambda: asyncio.sleep(0))


def test_removes_own_even_when_body_fails():
    f = Fake([])

    async def body():
        raise RuntimeError("boom")

    with pytest.raises(RuntimeError):
        run(f, {}, body)
    assert f.calls[-1] == "remove tmpnode-new" and "add tmpnode-new None" in f.calls


def test_idempotent_when_already_gone():
    f = Fake([], removable=False)
    run(f, {"tmpnode-old": {"member": "m"}}, lambda: asyncio.sleep(0))
    assert "add tmpnode-new m" in f.calls


def test_only_tmp_names_are_touched():
    assert tmp_leftovers([{"name": "newest-node"}, {"name": "tmpnode-s3"}], {"x": {}}) == ["tmpnode-s3"]


def test_remove_member_address_is_new_each_run():
    a = rm_member_email("t1", "s", 100)
    assert a == "delivered+t1-rm-s-100@resend.dev"
    assert rm_member_email("t1", "s", 101) != a


def test_stage_selection():
    assert stage_plan(3) == {"c": (0, 5, 0), "e_wait": False}
    assert stage_plan(8)["c"] == (0, 5, 0)
    assert stage_plan(12) == {"c": (15, 50, 15), "e_wait": True}
