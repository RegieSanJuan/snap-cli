"""Win32 launch, Job Object and process observations for this disposable probe."""

import _winapi
import ctypes
from ctypes import wintypes as w
import msvcrt
import os
import subprocess


DETACHED_PROCESS = 0x00000008
CREATE_BREAKAWAY_FROM_JOB = 0x01000000
DETACH = DETACHED_PROCESS | subprocess.CREATE_NEW_PROCESS_GROUP
CREATE_SUSPENDED = 0x00000004
KILL_ON_JOB_CLOSE = 0x00002000
JOB_PROCESS_ID_LIST = 3
JOB_EXTENDED_LIMIT = 9
WAIT_TIMEOUT = 258
WAIT_OBJECT_0 = 0
PROCESS_OBSERVE = 0x00101000  # SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION
MAX_JOB_PROCESSES = 128

kernel = ctypes.WinDLL("kernel32", use_last_error=True)


def bind(name, result, *args):
    function = getattr(kernel, name)
    function.restype = result
    function.argtypes = args
    return function


create_job = bind("CreateJobObjectW", w.HANDLE, w.LPVOID, w.LPCWSTR)
set_job = bind("SetInformationJobObject", w.BOOL, w.HANDLE, ctypes.c_int, w.LPVOID, w.DWORD)
query_job = bind("QueryInformationJobObject", w.BOOL, w.HANDLE, ctypes.c_int, w.LPVOID, w.DWORD,
                 ctypes.POINTER(w.DWORD))
assign = bind("AssignProcessToJobObject", w.BOOL, w.HANDLE, w.HANDLE)
in_job = bind("IsProcessInJob", w.BOOL, w.HANDLE, w.HANDLE, ctypes.POINTER(w.BOOL))
resume = bind("ResumeThread", w.DWORD, w.HANDLE)


class BasicLimits(ctypes.Structure):
    _fields_ = [
        ("PerProcessUserTimeLimit", ctypes.c_int64), ("PerJobUserTimeLimit", ctypes.c_int64),
        ("LimitFlags", w.DWORD), ("MinimumWorkingSetSize", ctypes.c_size_t),
        ("MaximumWorkingSetSize", ctypes.c_size_t), ("ActiveProcessLimit", w.DWORD),
        ("Affinity", ctypes.c_size_t), ("PriorityClass", w.DWORD), ("SchedulingClass", w.DWORD),
    ]


class ExtendedLimits(ctypes.Structure):
    _fields_ = [
        ("BasicLimitInformation", BasicLimits), ("IoInfo", ctypes.c_uint64 * 6),
        ("ProcessMemoryLimit", ctypes.c_size_t), ("JobMemoryLimit", ctypes.c_size_t),
        ("PeakProcessMemoryUsed", ctypes.c_size_t), ("PeakJobMemoryUsed", ctypes.c_size_t),
    ]


class JobPids(ctypes.Structure):
    _fields_ = [
        ("assigned", w.DWORD), ("count", w.DWORD),
        ("pids", ctypes.c_size_t * MAX_JOB_PROCESSES),
    ]


def checked(value, action):
    if not value:
        error = ctypes.get_last_error()
        raise ctypes.WinError(error, f"{action}: {ctypes.FormatError(error).strip()}")
    return value


def is_in_job(handle, job=None):
    result = w.BOOL()
    checked(in_job(handle, job, ctypes.byref(result)), "IsProcessInJob")
    return bool(result.value)


def current_process_in_job():
    return is_in_job(_winapi.GetCurrentProcess())


class Process:
    def __init__(self, pid, handle=None):
        self.pid = pid
        self.handle = handle if handle is not None else _winapi.OpenProcess(PROCESS_OBSERVE, False, pid)

    def poll(self):
        status = _winapi.WaitForSingleObject(self.handle, 0)
        if status == WAIT_TIMEOUT:
            return None
        if status != WAIT_OBJECT_0:
            raise RuntimeError(f"unexpected process wait result {status}")
        return _winapi.GetExitCodeProcess(self.handle)

    def wait(self, timeout):
        status = _winapi.WaitForSingleObject(self.handle, int(timeout * 1000))
        if status == WAIT_TIMEOUT:
            raise TimeoutError(f"Windows process {self.pid} did not exit within {timeout}s")
        if status != WAIT_OBJECT_0:
            raise RuntimeError(f"unexpected process wait result {status}")
        return _winapi.GetExitCodeProcess(self.handle)

    def kill(self):
        _winapi.TerminateProcess(self.handle, 1)

    def close(self):
        _winapi.CloseHandle(self.handle)


class Job:
    def __init__(self):
        self.handle = checked(create_job(None, None), "CreateJobObjectW")
        try:
            limits = ExtendedLimits()
            limits.BasicLimitInformation.LimitFlags = KILL_ON_JOB_CLOSE
            checked(set_job(self.handle, JOB_EXTENDED_LIMIT, ctypes.byref(limits),
                            ctypes.sizeof(limits)), "SetInformationJobObject")
        except BaseException:
            self.close()
            raise

    def close(self):
        _winapi.CloseHandle(self.handle)

    def contains(self, process):
        return is_in_job(process.handle, self.handle)

    def members(self):
        result = JobPids()
        checked(query_job(self.handle, JOB_PROCESS_ID_LIST, ctypes.byref(result),
                          ctypes.sizeof(result), None), "QueryInformationJobObject(ProcessIdList)")
        if result.count != result.assigned or result.count > MAX_JOB_PROCESSES:
            raise RuntimeError("incomplete Job Object PID list")
        return list(result.pids[:result.count])

    def launch(self, argv, stderr):
        # Permit inheritance only for the two redirected stdio handles, never the Job handle.
        with open(os.devnull, "r+b") as null:
            std_null, std_err = [msvcrt.get_osfhandle(f.fileno()) for f in (null, stderr)]
            startup = subprocess.STARTUPINFO(
                dwFlags=subprocess.STARTF_USESTDHANDLES,
                hStdInput=std_null, hStdOutput=std_null, hStdError=std_err,
                lpAttributeList={"handle_list": [std_null, std_err]},
            )
            os.set_handle_inheritable(std_null, True)
            os.set_handle_inheritable(std_err, True)
            try:
                hp, ht, pid, _ = _winapi.CreateProcess(
                    argv[0], subprocess.list2cmdline(argv), None, None, True,
                    CREATE_SUSPENDED | DETACH, None, None, startup,
                )
            finally:
                os.set_handle_inheritable(std_err, False)
            process = Process(pid, hp)
            try:
                checked(assign(self.handle, hp), "AssignProcessToJobObject before resume")
                if resume(ht) != 1:
                    raise ctypes.WinError(ctypes.get_last_error(), "ResumeThread did not return 1")
            except BaseException:
                try:
                    if process.poll() is None:
                        process.kill()
                    process.wait(3)
                finally:
                    process.close()
                raise
            finally:
                _winapi.CloseHandle(ht)
        return process


def detach(command):
    parent_in_job = current_process_in_job()
    flags = DETACH | (CREATE_BREAKAWAY_FROM_JOB if parent_in_job else 0)
    stdio = dict(stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    denied = None
    try:
        child = subprocess.Popen(command, creationflags=flags, **stdio)
    except OSError as error:
        if not parent_in_job or error.winerror != 5:
            raise
        denied = error.winerror
        flags = DETACH
        child = subprocess.Popen(command, creationflags=flags, **stdio)
    return child, dict(creation_flags=hex(flags), parent_in_job=parent_in_job,
                       breakaway_error=denied, child_in_job=is_in_job(child._handle))
