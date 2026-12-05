"""POSIX process observations and Linux Chrome exec setup for this spike."""

import ctypes
import json
import os
from pathlib import Path
import select
import signal
import subprocess
import sys
import time


LINUX = sys.platform == "linux"
MARKER = "SNAP_SPIKE_TREE"
DETACHED = {"start_new_session": True}


def linux_process(pid):
    try:
        raw = (Path("/proc") / str(pid) / "stat").read_text()
        fields = raw[raw.rindex(")") + 2:].split()
        return dict(pid=pid, state=fields[0], ppid=int(fields[1]), pgid=int(fields[2]),
                    sid=int(fields[3]), birth=fields[19], wait_status=int(fields[49]))
    except (FileNotFoundError, ProcessLookupError, PermissionError):
        return None


def darwin_processes():
    output = subprocess.check_output(
        ["/bin/ps", "-axo", "pid=,ppid=,pgid=,state=,lstart=,command="],
        text=True, errors="replace", timeout=2,
    )
    for line in output.splitlines():
        pid, ppid, pgid, state, day, month, date, clock, year, command = line.split(None, 9)
        yield dict(pid=int(pid), ppid=int(ppid), pgid=int(pgid), state=state,
                   birth=" ".join([day, month, date, clock, year])), command


def process(pid):
    if LINUX:
        return linux_process(pid)
    return next((row for row, _ in darwin_processes() if row["pid"] == pid), None)


def live(row):
    return row is not None and row["state"][0] not in "ZX"


def terminate(row):
    """Recheck process identity before using a signal. Linux also pins it with a pidfd."""
    pid = row["pid"]
    try:
        if LINUX:
            fd = os.pidfd_open(pid)
            try:
                if (current := linux_process(pid)) and current["birth"] == row["birth"]:
                    signal.pidfd_send_signal(fd, signal.SIGKILL)
            finally:
                os.close(fd)
        elif (current := process(pid)) and current["birth"] == row["birth"] and live(current):
            os.kill(pid, signal.SIGKILL)
    except ProcessLookupError:
        pass


class Tree:
    def __init__(self, profile, root):
        self.profile = str(profile)
        self.marker = profile.parent.name
        self.root = root
        self.tracked = {}

    def observe(self):
        rows = {}
        tagged = set()
        if LINUX:
            signature = f"{MARKER}={self.marker}".encode()
            for entry in Path("/proc").iterdir():
                if not entry.name.isdecimal() or not (row := linux_process(int(entry.name))):
                    continue
                pid = row["pid"]
                rows[pid] = row
                try:
                    if signature in (entry / "environ").read_bytes().split(b"\0"):
                        tagged.add(pid)
                except (FileNotFoundError, ProcessLookupError, PermissionError):
                    pass
        else:
            for row, command in darwin_processes():
                pid = row["pid"]
                rows[pid] = row
                if f"--snap-cli-session={self.marker}" in command or f"--user-data-dir={self.profile}" in command:
                    tagged.add(pid)

        root = rows.get(self.root)
        if self.root and self.root not in self.tracked and root and self.root in tagged:
            self.tracked[self.root] = root["birth"]
        matching = {pid for pid, birth in self.tracked.items()
                    if pid in rows and rows[pid]["birth"] == birth}
        same_group = {pid for pid, row in rows.items() if row["pgid"] == self.root}
        # A matching member anchors the isolated process group after its leader exits.
        if same_group & (matching | tagged):
            tagged |= same_group
        matching |= tagged
        while True:
            children = {pid for pid, row in rows.items() if row["ppid"] in matching}
            if children <= matching:
                break
            matching |= children
        self.tracked.update({pid: rows[pid]["birth"] for pid in matching})
        return [rows[pid] for pid in sorted(matching)]

    def emergency(self):
        for row in self.observe():
            if live(row):
                terminate(row)


def launch(argv, profile, stderr, pdeath=False, descriptors=()):
    env = {**os.environ, MARKER: profile.parent.name}
    command = argv
    if pdeath or descriptors:
        command = [sys.executable, str(Path(__file__).resolve()), str(os.getpid()),
                   str(int(pdeath)), ",".join(map(str, descriptors)), *argv]
    child = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                             stderr=stderr, pass_fds=descriptors, env=env, **DETACHED)
    return child, command


def exec_chrome(parent, pdeath, descriptors, argv):
    if pdeath:
        libc = ctypes.CDLL(None, use_errno=True)
        libc.prctl.argtypes = [ctypes.c_int, *([ctypes.c_ulong] * 4)]
        pr_set_pdeathsig = 1
        if libc.prctl(pr_set_pdeathsig, int(signal.SIGKILL), 0, 0, 0) != 0:
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error))
        if os.getppid() != parent:
            raise RuntimeError("controller died before PR_SET_PDEATHSIG was armed")
    if descriptors:
        import fcntl

        # Duplicate both originals above 4 before either dup2 can clobber an input.
        sources = [fcntl.fcntl(fd, fcntl.F_DUPFD_CLOEXEC, 10) for fd in descriptors]
        for fd in descriptors:
            os.close(fd)
        for source, target in zip(sources, (3, 4)):
            os.dup2(source, target, inheritable=True)
            os.close(source)
    os.execv(argv[0], argv)


class Pipe:
    def __init__(self):
        self.chrome_read, self.write = os.pipe()
        self.read, self.chrome_write = os.pipe()

    @property
    def chrome_fds(self):
        return self.chrome_read, self.chrome_write

    def close_chrome_fds(self):
        self.close("chrome_read", "chrome_write")

    def close(self, *ends):
        for end in ends:
            if (fd := getattr(self, end)) is not None:
                os.close(fd)
                setattr(self, end, None)

    def version(self):
        deadline = time.monotonic() + 12
        os.write(self.write, b'{"id":1,"method":"Browser.getVersion"}\0')
        data = bytearray()
        while len(data) < 65536:
            remaining = deadline - time.monotonic()
            if remaining <= 0 or not select.select([self.read], [], [], remaining)[0]:
                raise TimeoutError("CDP pipe version reply deadline exceeded")
            chunk = os.read(self.read, 65536 - len(data))
            if not chunk:
                raise RuntimeError("CDP pipe EOF before version reply")
            data.extend(chunk)
            while b"\0" in data:
                frame, _, remainder = data.partition(b"\0")
                data = bytearray(remainder)
                reply = json.loads(frame)
                if reply.get("id") == 1:
                    result = reply.get("result", {})
                    if not result.get("protocolVersion") or not result.get("product", "").startswith(
                        ("Chrome/", "HeadlessChrome/", "Edg/")
                    ):
                        raise RuntimeError("invalid CDP pipe version reply")
                    return result
        raise RuntimeError("CDP pipe reply exceeded 64 KiB")


if __name__ == "__main__":
    parent, pdeath, fds, *argv = sys.argv[1:]
    exec_chrome(int(parent), bool(int(pdeath)), tuple(map(int, fds.split(","))) if fds else (), argv)
