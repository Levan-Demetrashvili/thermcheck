"""Runs the real ThermCheck.exe against virtual NVIDIA cards (see nvml.c).

Only for GitHub Actions: it puts a pretend nvml.dll into System32, which would
break the NVIDIA driver on a real computer. Usage: run.py <ThermCheck.exe> <folder with the DLLs>
"""

import ctypes
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

SYSTEM_DLL = Path(os.environ["WINDIR"], "System32", "nvml.dll")
if os.environ.get("GITHUB_ACTIONS") != "true" or os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
    sys.exit("This only runs on GitHub's own cloud machines: it replaces a system file.")
if SYSTEM_DLL.exists():
    sys.exit("This machine has a real NVIDIA driver. Stopping.")

EXE, DLLS = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()

# Exit codes: see End::code in src/tune.rs
STOPPED, NOT_CONFIRMED, APP_CLOSED, SLEPT, ON_BATTERY, TOO_HOT = range(40, 46)
FAULT, ALREADY_TUNED, UNSUPPORTED, NO_PERMISSION, SETUP, RESET_FAILED = range(46, 52)

# profile: (curve shift, most of the maximum speed in %)
PROFILES = {
    "undervolt-light": (45, 90),
    "undervolt-medium": (90, 85),
    "undervolt-strong": (135, 80),
    "overvolt-light": (-45, None),
    "overvolt-medium": (-90, None),
}

# What each generation supports, from NVIDIA's NVML documentation:
# curve shift "for Maxwell or newer", speed cap "for Volta or newer".
GENERATIONS = {
    "Kepler": dict(offsets=0, caps=0),
    "Maxwell": dict(offsets=1, caps=0),
    "Pascal": dict(offsets=1, caps=0),
    "Volta": dict(offsets=1, caps=1),
    "Turing": dict(offsets=1, caps=1),
    "Ampere": dict(offsets=1, caps=1),
    "Ada": dict(offsets=1, caps=1),
    "Blackwell": dict(offsets=1, caps=1),
}

# Maximum graphics clocks are approximate; the tests don't depend on exact values.
CARDS = {
    "Kepler": {"GTX 650": 1058, "GTX 660": 1202, "GTX 680": 1202, "GTX 760": 1202, "GTX 780 Ti": 1202, "GT 710": 954},
    "Maxwell": {"GTX 750 Ti": 1320, "GTX 950": 1430, "GTX 960": 1430, "GTX 970": 1392, "GTX 980 Ti": 1392,
                "GTX 960M": 1176, "MX130": 1189},
    "Pascal": {"GT 1030": 1911, "GTX 1050 Ti": 1911, "GTX 1060": 1911, "GTX 1070": 1911, "GTX 1080 Ti": 1911,
               "GTX 1060 Laptop": 1911, "MX150": 1911, "TITAN Xp": 1911},
    "Volta": {"TITAN V": 1912},
    "Turing": {"GTX 1630": 2130, "GTX 1650": 2130, "GTX 1660 Ti": 2130, "RTX 2060": 2100, "RTX 2070 SUPER": 2100,
               "RTX 2080 Ti": 2100, "GTX 1650 Laptop": 2100, "RTX 2070 Max-Q": 2100, "MX450": 2100},
    "Ampere": {"RTX 3050": 2100, "RTX 3060": 2130, "RTX 3070": 2100, "RTX 3080": 2100, "RTX 3090 Ti": 2100,
               "RTX 2050 Laptop": 2100, "RTX 3050 Laptop": 2100, "RTX 3070 Laptop": 2100, "RTX 3080 Ti Laptop": 2100},
    "Ada": {"RTX 4060": 3105, "RTX 4070 SUPER": 3105, "RTX 4080": 3105, "RTX 4090": 3105, "RTX 4050 Laptop": 3105,
            "RTX 4060 Laptop": 3105, "RTX 4070 Laptop": 3105, "RTX 4090 Laptop": 3105},
    "Blackwell": {"RTX 5050": 3090, "RTX 5060 Ti": 3090, "RTX 5070": 3090, "RTX 5080": 3090, "RTX 5090": 3090,
                  "RTX 5060 Laptop": 3090, "RTX 5070 Ti Laptop": 3090, "RTX 5090 Laptop": 3090},
}

k32 = ctypes.WinDLL("kernel32", use_last_error=True)
k32.CreateEventW.restype = ctypes.c_void_p
k32.CreateEventW.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_wchar_p]
for f in (k32.SetEvent, k32.ResetEvent, k32.CloseHandle):
    f.argtypes = [ctypes.c_void_p]
k32.WaitForSingleObject.argtypes = [ctypes.c_void_p, ctypes.c_uint32]


class Rig:
    """One virtual card, one pretend app window, and the real guard process."""

    def __init__(self, exe=EXE, **card):
        self.dir = Path(tempfile.mkdtemp(prefix="vgpu-"))
        self.card = dict(offsets=1, caps=1, min=-1000, max=1000, clock=3105, temp=60, margin=9999, badzero=0, mode="ok")
        self.exe = exe
        self.set(**card)
        self.env = dict(os.environ, VGPU_DIR=str(self.dir))
        # stands in for the ThermCheck window: just waits until it is killed
        self.app = subprocess.Popen(["cmd", "/c", "set /p x="], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL)
        name = lambda what: rf"Local\ThermCheck.Tune.{self.app.pid}.{what}"
        self.applied, self.keep, self.stop = (
            k32.CreateEventW(None, 1, 0, name(w)) for w in ("applied", "keep", "stop"))
        self.guard = None

    def set(self, **changes):
        self.card.update(changes)
        tmp = self.dir / "card.tmp"
        tmp.write_text("".join(f"{k} {v}\n" for k, v in self.card.items()))
        for _ in range(200):  # Windows won't replace a file while the driver reads it
            try:
                return os.replace(tmp, self.dir / "card.txt")
            except PermissionError:
                time.sleep(0.005)
        raise RuntimeError("couldn't update card.txt")

    def state(self):
        p = self.dir / "state.txt"
        for _ in range(200):
            text = p.read_text().split() if p.exists() else ["0", "0"]
            if len(text) == 2:
                return int(text[0]), int(text[1])
            time.sleep(0.005)
        raise RuntimeError("state.txt stays empty")

    def set_state(self, shift, cap):
        (self.dir / "state.txt").write_text(f"{shift} {cap}")

    def log(self):
        p = self.dir / "log.txt"
        return [(a, int(b)) for a, b in (line.split() for line in p.read_text().splitlines())] if p.exists() else []

    def start(self, profile):
        self.profile = profile
        self.guard = subprocess.Popen([self.exe, "--gpu-tune", profile, str(self.app.pid)], env=self.env)
        return self

    def wait_applied(self, seconds=30):
        """True once the guard says the change is in place; False if it ended instead."""
        end = time.time() + seconds
        while time.time() < end:
            if k32.WaitForSingleObject(self.applied, 50) == 0:
                return True
            if self.guard.poll() is not None:
                return False
        raise AssertionError("the guard neither applied the change nor ended")

    def end(self, expected, factory=True, seconds=30):
        code = self.guard.wait(seconds)
        assert code == expected, f"exit code {code:#x}, expected {expected}"
        if factory:
            assert self.state() == (0, 0), f"not at factory settings: {self.state()}"
        self.check_log()

    def reset(self):
        code = subprocess.run([self.exe, "--gpu-tune-reset"], env=self.env, timeout=30).returncode
        assert (code, self.state()) == (STOPPED, (0, 0)), f"reset: {code}, {self.state()}"

    def check_log(self):
        """Rules that must hold after every single change, not just at the end."""
        shift = cap = 0
        allowed, percent = PROFILES[self.profile]
        for what, value in self.log():
            assert not what.startswith(("BAD", "OUT")), f"wrong driver call: {what} {value}"
            if what == "shift":
                assert value in (0, allowed), f"shift {value} is not part of {self.profile}"
                shift = value
            elif what in ("cap", "uncap"):
                cap = value
            elif what == "DRIVER_RESTART":
                shift = cap = 0
            if shift > 0:
                assert cap, "undervolted without a speed cap"
                assert cap <= self.card["clock"] * percent / 100, "cap too high"
                assert cap + shift <= self.card["clock"], "faster than the factory maximum"

    def close(self):
        for p in (self.guard, self.app):
            if p and p.poll() is None:
                p.kill()
                p.wait()
        for h in (self.applied, self.keep, self.stop):
            k32.CloseHandle(h)
        shutil.rmtree(self.dir, ignore_errors=True)


# ------------------------------------------------------------ every card
def card_test(generation, clock, profile):
    def test(rig):
        shift, percent = PROFILES[profile]
        rig.start(profile)
        possible = rig.card["offsets"] and (rig.card["caps"] or shift < 0)
        assert rig.wait_applied() == bool(possible)
        if not possible:
            return rig.end(UNSUPPORTED)
        now = rig.state()
        assert now[0] == shift and bool(now[1]) == (shift > 0), f"wrong settings on the card: {now}"
        k32.SetEvent(rig.keep)
        time.sleep(1.5)
        assert rig.state() == now, "changed while it was on"
        k32.SetEvent(rig.stop)
        rig.end(STOPPED)

    return test, dict(GENERATIONS[generation], clock=clock)


# ------------------------------------------------------------ things that go wrong
def trouble(expected, factory=True, **changes):
    """Turn tuning on, keep it, then change how the card behaves."""
    def test(rig):
        assert rig.start("undervolt-medium").wait_applied()
        k32.SetEvent(rig.keep)
        time.sleep(1.5)
        rig.set(**changes)
        rig.end(expected, factory)
    return test


def refused(expected):
    def test(rig):
        assert not rig.start("undervolt-light").wait_applied()
        rig.end(expected)
        assert rig.log() == [], f"touched the card: {rig.log()}"
    return test


def nobody_confirms(rig):
    began = time.time()
    assert rig.start("undervolt-light").wait_applied()
    rig.end(NOT_CONFIRMED, seconds=90)
    assert 58 <= time.time() - began <= 75, "the trial should last about a minute"


def stays_on_after_the_trial(rig):
    assert rig.start("undervolt-light").wait_applied()
    k32.SetEvent(rig.keep)
    time.sleep(75)
    assert rig.guard.poll() is None and rig.state()[0] == 45, "turned off although it was kept"
    k32.SetEvent(rig.stop)
    rig.end(STOPPED)


def app_is_killed(rig):
    assert rig.start("undervolt-strong").wait_applied()
    rig.app.kill()
    rig.end(APP_CLOSED)


def driver_restarts(rig):
    assert rig.start("undervolt-light").wait_applied()
    rig.set_state(0, 0)
    rig.end(FAULT)


def another_app_interferes(rig):
    assert rig.start("undervolt-light").wait_applied()
    rig.set_state(200, 0)
    rig.end(FAULT)


def already_tuned(rig):
    rig.set_state(150, 0)
    assert not rig.start("undervolt-light").wait_applied()
    assert rig.guard.wait(30) == ALREADY_TUNED
    assert rig.state() == (150, 0) and rig.log() == [], "changed another app's settings"
    rig.reset()


def unstable_card(rig):
    assert rig.start("undervolt-strong").wait_applied()
    rig.end(FAULT)
    assert ("DRIVER_RESTART", 135) in rig.log()


def driver_crashes(rig):
    assert rig.start("undervolt-medium").wait_applied()
    rig.set(mode="crash")
    code = rig.guard.wait(30)
    assert not 40 <= code <= 51, f"a crash looked like a normal end: {code}"
    rig.set(mode="ok")
    rig.reset()  # the "Set back to normal" button still works


def driver_freezes(rig):
    assert rig.start("undervolt-medium").wait_applied()
    # a healthy guard keeps signalling ...
    for _ in range(3):
        k32.ResetEvent(rig.applied)
        assert k32.WaitForSingleObject(rig.applied, 5000) == 0, "no heartbeat"
    # ... a frozen one goes silent, which is how the app notices
    rig.set(mode="hang")
    time.sleep(3)
    k32.ResetEvent(rig.applied)
    assert k32.WaitForSingleObject(rig.applied, 5000) != 0, "still signalling although the driver hangs"
    rig.guard.kill()
    rig.guard.wait()
    rig.set(mode="ok")
    rig.reset()


def random_trouble(seed):
    """Random card, level, stability and accident at a random moment."""
    r = random.Random(seed)
    generation = r.choice(["Maxwell", "Pascal", "Turing", "Ampere", "Ada", "Blackwell"])
    card = dict(GENERATIONS[generation], clock=r.randrange(900, 3300), margin=r.choice([30, 60, 100, 9999]),
                min=-r.choice([0, 60, 500, 1000]), max=r.choice([0, 60, 500, 1000]), badzero=r.choice([0, 0, 1, 3]))

    def test(rig):
        rig.start(r.choice(list(PROFILES)))
        if rig.wait_applied():
            if r.random() < 0.7:
                k32.SetEvent(rig.keep)
            time.sleep(r.random() * 3)
            accident = r.choice(["hot", "notemp", "restart", "killed", "stop", "stop"])
            if accident == "hot":
                rig.set(temp=r.randrange(88, 110))
            elif accident == "notemp":
                rig.set(mode="notemp")
            elif accident == "restart":
                rig.set_state(0, 0)
            elif accident == "killed":
                rig.app.kill()
            else:
                k32.SetEvent(rig.stop)
        code = rig.guard.wait(40)
        assert 40 <= code < RESET_FAILED, f"unexpected exit code {code:#x}"
        assert rig.state() == (0, 0), f"not at factory settings: {rig.state()}"
        rig.check_log()

    return test, card


TROUBLE = {
    "nobody confirms": (nobody_confirms, {}),
    "stays on after the trial": (stays_on_after_the_trial, {}),
    "app is killed": (app_is_killed, {}),
    "card gets hot": (trouble(TOO_HOT, temp=88), {}),
    "temperature sensor fails": (trouble(FAULT, mode="notemp"), {}),
    "card disappears": (trouble(RESET_FAILED, factory=False, mode="lost"), {}),
    "driver restarts": (driver_restarts, {}),
    "driver crashes": (driver_crashes, {}),
    "driver freezes": (driver_freezes, {}),
    "another app interferes": (another_app_interferes, {}),
    "already tuned by another app": (already_tuned, {}),
    "unstable card": (unstable_card, dict(margin=100)),
    "returning to normal needs retries": (trouble(TOO_HOT, temp=99), dict(badzero=4)),
    "already hot": (refused(TOO_HOT), dict(temp=90)),
    "no temperature sensor": (refused(UNSUPPORTED), dict(mode="notemp")),
    "locked by the laptop maker": (refused(UNSUPPORTED), dict(min=0, max=0)),
    "nonsense maximum speed": (refused(UNSUPPORTED), dict(clock=0)),
    "no administrator rights": (refused(NO_PERMISSION), dict(mode="noperm")),
}


def reset_button(expected, shift=0):
    """"Set back to normal", also when another app changed the card."""
    def test(rig):
        rig.set_state(shift, 0)
        code = subprocess.run([rig.exe, "--gpu-tune-reset"], env=rig.env, timeout=30).returncode
        assert (code, rig.state()) == (expected, (0, 0)), f"{code}, {rig.state()}"
    return test


for generation, supports in GENERATIONS.items():
    TROUBLE[f"set back to normal, {generation}"] = (
        (reset_button(STOPPED, 150) if supports["offsets"] else reset_button(UNSUPPORTED)), supports)


def refuses_the_change(profile):
    def test(rig):
        assert not rig.start(profile).wait_applied()
        rig.end(NO_PERMISSION)
        assert rig.log() == []
    return test


for p in PROFILES:
    TROUBLE[f"no administrator rights, {p}"] = (refuses_the_change(p), dict(mode="noperm"))
del TROUBLE["no administrator rights"]


def driver_reports_zero(rig):
    """Some early R555 drivers always report 0. The change can't be checked, so it must be undone."""
    assert not rig.start("undervolt-light").wait_applied()
    rig.end(FAULT)


TROUBLE["driver always reports zero"] = (driver_reports_zero, dict(mode="readszero"))


def run(tests, workers):
    def one(item):
        name, (test, card) = item
        rig = None
        try:
            rig = Rig(**card)
            test(rig)
            return name, None
        except Exception:
            return name, traceback.format_exc(limit=-2) + (f"log: {rig.log()}\n" if rig else "")
        finally:
            if rig:
                rig.close()

    with ThreadPoolExecutor(workers) as pool:
        results = list(pool.map(one, tests.items()))
    return [(n, e) for n, e in results if e], len(results)


def install(dll):
    shutil.copy(DLLS / dll, SYSTEM_DLL)


def main():
    failures = []

    def group(title, tests, workers=24):
        t = time.time()
        failed, total = run(tests, workers)
        failures.extend(failed)
        print(f"{'FAILED' if failed else 'passed'}  {title}: {total - len(failed)} of {total} ({time.time() - t:.0f} s)",
              flush=True)

    # No NVIDIA driver at all, but a planted nvml.dll next to the program:
    # loading that as administrator would be a security hole.
    planted = Path(tempfile.mkdtemp(prefix="planted-"))
    shutil.copy(EXE, planted)
    shutil.copy(DLLS / "nvml.dll", planted)
    group("computers without an NVIDIA driver", {
        "no driver": (refused(UNSUPPORTED), {}),
        "set back to normal": (reset_button(UNSUPPORTED), {}),
        "planted driver file is ignored": (refused(UNSUPPORTED), dict(exe=planted / EXE.name)),
    })

    install("nvml-old.dll")
    group("drivers from before R555", {
        "set back to normal": (reset_button(UNSUPPORTED), {}),
        **{p: (old_driver(p), {}) for p in PROFILES}})

    install("nvml.dll")
    for generation, cards in CARDS.items():
        group(f"{generation} ({len(cards)} cards x {len(PROFILES)} levels)", {
            f"{card}, {p}": card_test(generation, clock, p) for card, clock in cards.items() for p in PROFILES})
    group("things that go wrong", TROUBLE)
    group("random accidents", {f"random #{seed}": random_trouble(seed) for seed in range(200)})

    for name, error in failures:
        print(f"\n--- {name}\n{error}")
    sys.exit(bool(failures))


def old_driver(profile):
    def test(rig):
        assert not rig.start(profile).wait_applied()
        rig.end(UNSUPPORTED)
        assert rig.log() == []
    return test


if __name__ == "__main__":
    main()
