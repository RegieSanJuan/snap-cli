"""Run the temporary P0-04 evidence probes and append a bounded text artifact."""

import argparse
import json
import os
from pathlib import Path
import platform
import re
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time

WIN = sys.platform == "win32"
LINUX = sys.platform == "linux"
if WIN:
    import spike_windows as native
else:
    import spike_posix as native

ROOT = Path(__file__).resolve().parent
PYTHON = [sys.executable, "-B", "-u", str(Path(__file__).resolve())]
STARTUP = 40
TEARDOWN = 6
PROFILE_CLEANUP = 3


def elapsed(start):
    return round((time.monotonic() - start) * 1000, 2)


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def until(predicate, seconds, description):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if result := predicate():
            return result
        time.sleep(0.05)
    raise TimeoutError(f"{description} exceeded {seconds}s")


def report(event, **fields):
    print(json.dumps(dict(event=event, **fields)), flush=True)


def publish(path, value):
    temporary = path.with_suffix(".tmp")
    temporary.write_text(json.dumps(value), encoding="utf-8")
    temporary.replace(path)


def read(path):
    return json.loads(path.read_text(encoding="utf-8")) if path.exists() else None


def discover():
    if WIN:
        roots = [os.environ.get(key) for key in ("ProgramW6432", "ProgramFiles", "ProgramFiles(x86)",
                                                "LOCALAPPDATA")]
        known = [Path(root) / "Google/Chrome/Application/chrome.exe" for root in roots if root]
        names = ("chrome.exe",)
    elif LINUX:
        # Exec the real ELF directly for the Linux parent-death trial.
        known = [Path("/opt/google/chrome/chrome")]
        names = ("google-chrome-stable", "google-chrome", "chromium", "chromium-browser")
    else:
        names = ("google-chrome", "chromium")
        apps = ("Google Chrome", "Chromium", "Microsoft Edge", "Google Chrome for Testing")
        known = [root / f"{app}.app/Contents/MacOS/{app}"
                 for root in (Path("/Applications"), Path.home() / "Applications") for app in apps]
    override = os.environ.get("SPIKE_CHROME")
    candidates = [Path(override)] if override else [*known, *(Path(p) for name in names
                                                            if (p := shutil.which(name)))]
    report("discovery_candidates", candidates=[str(path) for path in candidates])
    for path in candidates:
        if path.is_file() and os.access(path, os.X_OK):
            return path.resolve()
    raise RuntimeError("installed Chrome not found; SPIKE_CHROME can name a specific executable")


def run_command(command, deadline, env=None):
    report("command", argv=list(map(str, command)), deadline_s=deadline)
    started = time.monotonic()
    result = subprocess.run(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                            text=True, encoding="utf-8", errors="replace", timeout=deadline, env=env)
    report("command_exit", code=result.returncode, elapsed_ms=elapsed(started),
           output=result.stdout[:12000])
    result.check_returncode()
    return result.stdout.strip()


def version(chrome):
    if WIN:
        # Chrome is a GUI executable on Windows. Its file version is available before CDP.
        command = ["powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
                   "(Get-Item -LiteralPath $env:SNAP_SPIKE_CHROME).VersionInfo.ProductVersion"]
        result = run_command(command, 10, {**os.environ, "SNAP_SPIKE_CHROME": str(chrome)})
    else:
        result = run_command([chrome, "--version"], 10)
    require(re.search(r"\d+\.\d+\.\d+\.\d+", result), "Chrome version not reported")
    report("chrome_installation", executable=str(chrome), version=result)


def cdp(mode, profile):
    output = run_command(["node", str(ROOT / "cdp.mjs"), mode, str(profile)], 34)
    if mode == "close":
        events = [json.loads(line) for line in output.splitlines() if line.startswith("{")]
        outcomes = [row for row in events if row.get("method") == "Browser.close"]
        require(len(outcomes) == 1, "Browser.close did not record exactly one outcome")
        outcome = outcomes[0]
        require(outcome["event"] == "cdp_transport_disconnect"
                or (outcome["event"] == "cdp_reply" and outcome["ok"]),
                "Browser.close did not reply successfully or disconnect")
        return outcome["event"]
    for line in output.splitlines():
        if line.startswith('{"event":"cdp_pids"'):
            return json.loads(line)["processes"]
    raise RuntimeError("Chrome's CDP PID inventory is missing")


def reconcile_job_members(job, root_pid, processes):
    members = set(job.members())
    report("job_membership_sample", root_pid=root_pid, pids=sorted(members))
    require(root_pid in members, f"Chrome root {root_pid} missing from Job Object")
    for pid in sorted({row["pid"] for row in processes} - members):
        # The CDP and Job snapshots are sequential, so a renderer can exit between them.
        try:
            process = native.Process(pid)
        except OSError as error:
            report("cdp_pid_missing_from_job_snapshot", pid=pid, winerror=error.winerror)
            if error.winerror != 87:
                raise
            continue
        try:
            in_job = job.contains(process)
            code = process.poll()
            report("cdp_pid_missing_from_job_snapshot", pid=pid, in_job=in_job, exit_code=code)
            require(in_job or code is not None, f"live CDP PID {pid} outside the Job Object")
            if in_job and code is None:
                members.add(pid)
        finally:
            process.close()
    return sorted(members)


def controller(mode, work, chrome):
    profile = work / "profile"
    profile.mkdir()
    transport = "--remote-debugging-pipe" if mode.startswith("pipe-") else "--remote-debugging-port=0"
    argv = [chrome, "--headless", f"--user-data-dir={profile}", "--no-first-run",
            "--no-default-browser-check", f"--snap-cli-session={work.name}", transport, "about:blank"]
    argv.insert(-1, "--disable-background-networking")
    if transport.endswith("=0"):
        argv.insert(-1, "--remote-debugging-address=127.0.0.1")
    job = None
    pipe = None
    browser = None
    started = time.monotonic()
    try:
        with (work / "chrome.stderr").open("wb") as stderr:
            if WIN:
                job = native.Job()
                report("startup", argv=argv, controller_pid=os.getpid(),
                       controller_in_job=native.current_process_in_job(),
                       flags="CREATE_SUSPENDED | DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP",
                       job_limit="JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE (0x2000); unnamed, noninherited")
                browser = job.launch(argv, stderr)
            else:
                if transport == "--remote-debugging-pipe":
                    pipe = native.Pipe()
                report("startup", argv=argv, controller_pid=os.getpid(), setsid=True,
                       pdeathsig="SIGKILL" if mode == "pdeath" else None,
                       chrome_pipe_fds={"3": "read", "4": "write"} if pipe else None)
                browser, command = native.launch(argv, profile, stderr, mode == "pdeath",
                                                 pipe.chrome_fds if pipe else ())
                report("spawn_command", argv=command)
                if pipe:
                    pipe.close_chrome_fds()
        publish(work / "launch.json", {"pid": browser.pid})
        report("chrome_started", pid=browser.pid, elapsed_ms=elapsed(started))
        if pipe:
            sent = time.monotonic()
            result = pipe.version()
            require(not (profile / "DevToolsActivePort").exists(), "pipe launch wrote a TCP DevTools port file")
            report("pipe_version", framing="NUL", id=1, elapsed_ms=elapsed(sent),
                   product=result["product"], protocol=result["protocolVersion"])
            processes = []
        else:
            processes = cdp("ax" if mode == "websocket" else "live", profile)
            root = next(p["pid"] for p in processes if p["type"] == "browser")
            require(root == browser.pid, f"CDP browser PID {root} differs from spawned PID {browser.pid}")
        members = reconcile_job_members(job, browser.pid, processes) if job else []
        require(browser.poll() is None, f"Chrome exited before teardown: {browser.poll()}")
        publish(work / "ready.json", dict(pid=browser.pid, job_members=members, cdp_pids=processes,
                                         ready_ms_from_spawn=elapsed(started)))
        report("close_request_wait", pid=browser.pid, job_held=job is not None, deadline_s=50)
        until(lambda: (work / "close").exists(), 50, "controller close command")
        closing = time.monotonic()
        if pipe:
            report("close_requested", action="close both controller pipe descriptors")
            pipe.close("write", "read")
            close_outcome = "pipe_closed"
        else:
            report("close_requested", action="Browser.close")
            close_outcome = cdp("close", profile)
        try:
            exit_code = browser.wait(timeout=TEARDOWN)
        except (TimeoutError, subprocess.TimeoutExpired):
            report("chrome_exit_deadline", pid=browser.pid, deadline_s=TEARDOWN,
                   elapsed_ms=elapsed(closing))
            raise
        report("chrome_exit_before_cleanup", pid=browser.pid, code=exit_code, elapsed_ms=elapsed(closing))
        require(exit_code == 0, f"Chrome returned {exit_code} during normal close")
        if job:
            report("job_members_before_close", pids=job.members())
        proof = dict(pid=browser.pid, code=exit_code, close_outcome=close_outcome,
                     job_held=job is not None)
        publish(work / "close-proof.json", proof)
        report("close_proof_published", **proof)
    finally:
        if pipe:
            pipe.close("read", "write", "chrome_read", "chrome_write")
        if browser and browser.poll() is not None:
            report("chrome_last_exit_status", pid=browser.pid, code=browser.poll())
        if WIN:
            if job:
                report("job_release", root_exit_code=browser.poll() if browser else None)
                job.close()
            if browser:
                try:
                    if browser.poll() is None:
                        report("controller_emergency_job_close", code=browser.wait(timeout=3))
                finally:
                    browser.close()


def observe(tree, handles):
    if WIN:
        rows = []
        for handle in handles:
            code = handle.poll()
            rows.append(dict(pid=handle.pid, live=code is None, exit_code=code))
        return rows
    return [dict(row, live=native.live(row)) for row in tree.observe()]


def wait_for_death(tree, handles, seconds, started):
    rows = []
    exit_observations = {}
    deadline = time.monotonic() + seconds
    empty_since = None
    while time.monotonic() < deadline:
        rows = observe(tree, handles)
        for row in rows:
            if not row["live"] and row["pid"] not in exit_observations:
                exit_observations[row["pid"]] = dict(row, first_observed_ms=elapsed(started))
        if any(row["live"] for row in rows):
            empty_since = None
        else:
            now = time.monotonic()
            empty_since = empty_since or now
            if now - empty_since >= 0.25:
                return True, rows, elapsed(started), list(exit_observations.values())
        time.sleep(0.05)
    return False, rows, elapsed(started), list(exit_observations.values())


def open_job_members(ready, handles):
    for pid in ready["job_members"]:
        try:
            handles.append(native.Process(pid))
        except OSError as error:
            report("job_member_handle_open_failed", pid=pid, winerror=error.winerror)
            if error.winerror != 87 or pid == ready["pid"]:
                raise
    report("job_member_handles_opened", pids=[handle.pid for handle in handles])


def kill_controller(parent):
    if parent.poll() is None:
        report("controller_kill", pid=parent.pid, action="TerminateProcess(1)" if WIN else "SIGKILL")
        parent.kill()
    return parent.wait(timeout=3)


def log_tail(path):
    if not path.exists():
        return
    with path.open("rb") as stream:
        stream.seek(0, os.SEEK_END)
        size = stream.tell()
        stream.seek(max(0, size - 12000))
        content = stream.read(12000).decode("utf-8", errors="replace")
    content = re.sub(r"ws://\S+/devtools/browser/[a-fA-F0-9-]+", "[loopback DevTools endpoint]", content)
    report("log_tail", file=path.name, bytes_total=size, output=content)


def wait_ready(path, parent):
    def probe():
        require(parent.poll() is None, f"controller {parent.pid} exited early with {parent.poll()}")
        return read(path)

    return until(probe, STARTUP, "Chrome controller readiness")


def browser_probe(mode, chrome, work):
    require(chrome is not None, "Chrome installation discovery or version failed")
    command = [*PYTHON, "controller", mode, str(work), str(chrome)]
    report("command", argv=command, deadline_s=STARTUP, phase="controller readiness")
    with (work / "controller.log").open("wb") as output:
        parent = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=output,
                                  stderr=subprocess.STDOUT)
    handles = []
    tree = None
    try:
        ready = wait_ready(work / "ready.json", parent)
        report("browser_ready", controller_pid=parent.pid, **ready)
        if WIN:
            open_job_members(ready, handles)
        else:
            tree = native.Tree(work / "profile", ready["pid"])
        before = observe(tree, handles)
        report("pre_teardown_observation", rows=before)
        live_pids = {row["pid"] for row in before if row["live"]}
        require(ready["pid"] in live_pids and len(live_pids) > 1,
                "did not observe both a live Chrome root and at least one live descendant")
        if mode == "pdeath":
            root = next(row for row in before if row["pid"] == ready["pid"])
            require(root["ppid"] == parent.pid, "Chrome is not a direct child of the PDEATHSIG controller")
        started = time.monotonic()
        if mode in {"websocket", "pipe-close"}:
            (work / "close").touch()
            report("observer_close_requested", pid=ready["pid"], controller_pid=parent.pid)
            code = parent.wait(timeout=15)
            report("controller_exit", code=code, elapsed_ms=elapsed(started))
            require(code == 0, f"controller returned {code} during normal close")
            proof = read(work / "close-proof.json")
            expected = {"cdp_reply", "cdp_transport_disconnect"} if mode == "websocket" else {"pipe_closed"}
            require(proof and proof["pid"] == ready["pid"] and proof["code"] == 0
                    and proof["job_held"] == WIN and proof["close_outcome"] in expected,
                    "controller did not prove the expected close and zero root exit before cleanup")
            report("observer_close_proof", **proof)
        else:
            code = kill_controller(parent)
            report("controller_exit", code=code, elapsed_ms=elapsed(started))
            require(code == (1 if WIN else -signal.SIGKILL), "controller did not die from requested kill")
        if mode == "ws-crash":
            before_reap = observe(tree, handles)
            report("pre_marker_reap_observation", rows=before_reap, elapsed_ms=elapsed(started))
            require(any(row["pid"] == ready["pid"] and row["live"] for row in before_reap),
                    "did not observe the Chrome root surviving the uncoupled WebSocket controller")
            tree.emergency()
        dead, rows, timing, exits = wait_for_death(tree, handles, TEARDOWN, started)
        report("post_teardown_observation", rows=rows, no_live_observed=dead, elapsed_ms=timing,
               exited_observations=exits,
               exit_status_note=None if WIN else "raw wait_status only meaningful for Linux zombies")
        require(dead, "live Chrome processes survived the teardown deadline before emergency cleanup")
    except Exception as error:
        report("browser_probe_error", error=str(error))
        raise
    finally:
        try:
            if parent.poll() is None:
                report("emergency_controller_exit", code=kill_controller(parent))
            if not WIN:
                if tree is None:
                    launch = read(work / "launch.json")
                    tree = native.Tree(work / "profile", launch["pid"] if launch else None)
                before_emergency = observe(tree, handles)
                if any(row["live"] for row in before_emergency):
                    report("pre_emergency_observation", rows=before_emergency)
                    deadline = time.monotonic() + 3
                    while time.monotonic() < deadline:
                        tree.emergency()
                        remaining = observe(tree, handles)
                        if not any(row["live"] for row in remaining):
                            break
                        time.sleep(0.05)
                    report("post_emergency_observation", rows=remaining)
                    require(not any(row["live"] for row in remaining), "scoped emergency cleanup failed")
            elif handles:
                report("final_job_handle_observation", rows=observe(tree, handles))
        finally:
            for handle in handles:
                handle.close()
            for name in ("controller.log", "chrome.stderr"):
                log_tail(work / name)


def detach_parent(work):
    command = [*PYTHON, "detach-child", str(work)]
    if WIN:
        child, details = native.detach(command)
    else:
        child = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                                 stderr=subprocess.DEVNULL, **native.DETACHED)
        details = dict(setsid=True, pgid=os.getpgid(child.pid), sid=os.getsid(child.pid))
    publish(work / "parent.json", dict(pid=os.getpid(), child=child.pid, argv=command, **details))
    time.sleep(10)
    raise TimeoutError("observer did not kill detaching parent")


def detach_child(work):
    publish(work / "child.json", {"pid": os.getpid()})
    # The watchdog bounds the lifetime even if the observer fails before sending "ping".
    until(lambda: (work / "ping").exists(), 12, "detached child ping")
    publish(work / "pong.json", {"pid": os.getpid()})
    until(lambda: (work / "stop").exists(), 3, "detached child shutdown")


def detached_probe(work):
    command = [*PYTHON, "detach-parent", str(work)]
    report("command", argv=command, deadline_s=5)
    started = time.monotonic()
    parent = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, **({} if WIN else native.DETACHED))
    handle = None
    try:
        details = wait_ready(work / "parent.json", parent)
        require(parent.poll() is None, "detaching parent exited before signal")
        killed = time.monotonic()
        if WIN:
            report("detaching_parent_kill", pid=parent.pid, action="TerminateProcess(1)")
            parent.kill()
        else:
            report("detaching_parent_kill", pid=parent.pid, pgid=parent.pid, action="SIGKILL isolated group")
            os.killpg(parent.pid, signal.SIGKILL)
        stdout, stderr = parent.communicate(timeout=5)
        report("parent_stdio_eof", parent_pid=parent.pid, code=parent.returncode,
               ms_from_spawn=elapsed(started), ms_from_kill=elapsed(killed),
               stdout_bytes=len(stdout), stderr_bytes=len(stderr),
               stderr=stderr.decode("utf-8", errors="replace")[:1000])
        require(parent.returncode == (1 if WIN else -signal.SIGKILL) and not stdout and not stderr,
                "detaching parent did not die as requested or left stdio output")
        pid = details["child"]
        report("detached_launch", **details)
        if WIN:
            handle = native.Process(pid)
            require(handle.poll() is None, "detached Windows child exited before parent stdio EOF")
        else:
            require(details["sid"] == pid == details["pgid"], "detached child lacks a separate POSIX session")
        require(until(lambda: read(work / "child.json"), 2, "detached child startup")["pid"] == pid,
                "unexpected detached child PID")
        (work / "ping").touch()
        require(until(lambda: read(work / "pong.json"), 2, "post-EOF ping/pong")["pid"] == pid,
                "detached child did not respond after parent stdio EOF")
        report("detached_child_alive_after_eof", child_pid=pid, elapsed_ms=elapsed(started),
               identity=None if WIN else native.process(pid))
        (work / "stop").touch()
        if WIN:
            code = handle.wait(3)
            require(code == 0, f"detached child exited with {code}")
        else:
            until(lambda: not native.live(native.process(pid)), 3, "detached child exit")
            code = None
        report("detached_child_exit", pid=pid, code=code, elapsed_ms=elapsed(started))
    finally:
        (work / "ping").touch()
        (work / "stop").touch()
        if parent.poll() is None:
            kill_controller(parent)
        if handle:
            handle.close()


def suite():
    parser = argparse.ArgumentParser()
    parser.add_argument("--evidence", required=True, type=Path)
    args = parser.parse_args()
    require(WIN or LINUX or sys.platform == "darwin", "unsupported host OS")
    args.evidence.parent.mkdir(parents=True, exist_ok=True)
    with args.evidence.open("a", encoding="utf-8", buffering=1) as output:
        original = sys.stdout
        sys.stdout = output
        try:
            return run_suite()
        finally:
            sys.stdout = original


def cleanup_work(work):
    def remove_error(operation, path, exc_info):
        error = exc_info[1]
        if isinstance(error, FileNotFoundError):
            return
        if WIN and isinstance(error, PermissionError) and operation in (os.unlink, os.rmdir):
            try:
                attributes = os.lstat(path).st_file_attributes
                if (attributes & stat.FILE_ATTRIBUTE_READONLY
                        and not attributes & stat.FILE_ATTRIBUTE_REPARSE_POINT):
                    os.chmod(path, stat.S_IWRITE)
                    operation(path)
                    return
            except FileNotFoundError:
                return
        raise error

    started = time.monotonic()
    deadline = started + PROFILE_CLEANUP
    attempts = 0
    while True:
        attempts += 1
        try:
            shutil.rmtree(work, onerror=remove_error)
            if attempts > 1:
                report("profile_cleanup_recovered", path=str(work), attempts=attempts,
                       elapsed_ms=elapsed(started))
            return
        except OSError as error:
            remaining = deadline - time.monotonic()
            if not WIN or getattr(error, "winerror", None) not in {5, 32, 33} or remaining <= 0:
                raise
            if attempts == 1:
                report("profile_cleanup_retry", path=str(work), error=str(error),
                       deadline_s=PROFILE_CLEANUP)
            time.sleep(min(0.05, remaining))
            if time.monotonic() >= deadline:
                raise


def run_suite():
    report("environment", os=platform.platform(), version=platform.version(), machine=platform.machine(),
           python=sys.version, image_os=os.environ.get("ImageOS"), image_version=os.environ.get("ImageVersion"))
    if LINUX:
        settings = {}
        for name in ("apparmor_restrict_unprivileged_userns", "unprivileged_userns_clone"):
            try:
                settings[name] = (Path("/proc/sys/kernel") / name).read_text().strip()
            except OSError as error:
                settings[name] = {"errno": error.errno}
        report("linux_sandbox_context", euid=os.geteuid(), **settings)
    result = {}
    chrome = None
    try:
        run_command(["node", "--version"], 5)
        selected = discover()
        version(selected)
        chrome = selected
        result["discovery"] = "pass"
    except Exception as error:
        report("probe_failed", name="discovery", error=str(error))
        result["discovery"] = "fail"
    modes = ["detach", "websocket"]
    modes += ["job-crash"] if WIN else ["pipe-close", "pipe-crash", "ws-crash"]
    if LINUX:
        modes.append("pdeath")
    for mode in modes:
        report("probe_start", name=mode)
        started = time.monotonic()
        work = None
        result[mode] = "fail"
        try:
            work = Path(tempfile.mkdtemp(prefix=f"snap-spike-{mode}-"))
            if mode == "detach":
                detached_probe(work.resolve())
            else:
                browser_probe(mode, chrome, work.resolve())
            result[mode] = "pass"
        except Exception as error:
            report("probe_failed", name=mode, error=str(error))
        finally:
            if work is not None:
                try:
                    cleanup_work(work)
                except OSError as error:
                    report("profile_cleanup_failed", name=mode, path=str(work), error=str(error))
                    result[mode] = "fail"
        report("probe_end", name=mode, result=result[mode], elapsed_ms=elapsed(started))
    exit_code = int("fail" in result.values())
    report("summary", results=result, exit_code=exit_code)
    return exit_code


if __name__ == "__main__":
    subcommand = sys.argv[1]
    if subcommand == "controller":
        controller(sys.argv[2], Path(sys.argv[3]), sys.argv[4])
    elif subcommand == "detach-parent":
        detach_parent(Path(sys.argv[2]))
    elif subcommand == "detach-child":
        detach_child(Path(sys.argv[2]))
    else:
        raise SystemExit(suite())
