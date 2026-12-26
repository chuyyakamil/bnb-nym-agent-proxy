"""Cleanup must never reach the host namespace. sudo, Popen and signals are stubbed: nothing is started or killed.

    python3 -m unittest discover -s bench/leakcheck -t bench
"""
import os
import signal
import subprocess
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

from leakcheck import netns, nskill

HOST = os.readlink("/proc/self/ns/net")
OTHER = "net:[1]"


def namespace_inode(number):
    real = os.fstat

    def fstat(fd):
        is_ns = os.readlink("/proc/self/fd/%d" % fd).startswith("net:[")
        return SimpleNamespace(st_ino=number) if is_ns else real(fd)
    return mock.patch.object(netns.os, "fstat", fstat)


class Holder:
    """Stands in for the sudo process that holds the namespace."""
    line = ""
    pid = 4242
    returncode = None

    def __init__(self, cmd, **kw):
        Path(cmd[-1]).write_text(self.line)

    def poll(self):
        return self.returncode

    def wait(self, timeout=None):
        if self.returncode is None:
            raise subprocess.TimeoutExpired("holder", timeout)
        return self.returncode


class SessionCleanup(unittest.TestCase):
    def run_session(self, line, exited=None, ignores_term=False, host=HOST):
        calls, holders = [], []

        class H(Holder):
            def __init__(self, cmd, **kw):
                super().__init__(cmd, **kw)
                holders.append(self)
        H.line, H.returncode = line, exited

        def sudo(*args, **kw):
            if args[0] == "readlink":
                return SimpleNamespace(stdout=host + "\n", returncode=0)
            calls.append(args)
            if args[0] == "pkill" or (args[:2] == ("kill", "-TERM") and not ignores_term):
                holders[0].returncode = -15
            return SimpleNamespace(stdout="", returncode=0)

        wait = netns.Session._wait
        with tempfile.TemporaryDirectory() as d, mock.patch.object(netns, "sudo", sudo), \
                mock.patch.object(netns.subprocess, "Popen", H), \
                mock.patch.object(netns.Session, "_wait", staticmethod(lambda c, w: wait(c, w, 0.3))):
            s = netns.Session(d)
            with self.assertRaises((RuntimeError, OSError)) as e:
                s.__enter__()
        self.assertEqual(s.ns, {})
        return calls, str(e.exception), holders[0]

    def assert_only_holder_touched(self, calls):
        self.assertFalse([c for c in calls if "nsenter" in c or any("nskill" in str(a) for a in c)], calls)
        for c in calls:
            self.assertEqual(c[-1], "4242")

    def test_pid_reused_by_host_process(self):
        # the holder reported its own namespace, but the pid now belongs to a process in ours
        calls, err, holder = self.run_session("%d %s\n" % (os.getpid(), OTHER))
        self.assertIn("no private network namespace", err)
        self.assert_only_holder_touched(calls)
        self.assertIsNotNone(holder.returncode)

    def test_holder_reports_host_namespace(self):
        calls, err, _ = self.run_session("%d %s\n" % (os.getpid(), HOST))
        self.assertIn("no private network namespace", err)
        self.assert_only_holder_touched(calls)

    def test_pid_reused_in_another_private_namespace(self):
        with namespace_inode(2):
            calls, err, _ = self.run_session("%d %s\n" % (os.getpid(), OTHER))
        self.assertIn("no private network namespace", err)
        self.assert_only_holder_touched(calls)

    def test_host_namespace_cannot_be_read(self):
        with namespace_inode(1):
            calls, err, _ = self.run_session("%d %s\n" % (os.getpid(), OTHER), host="")
        self.assertIn("no private network namespace", err)
        self.assert_only_holder_touched(calls)

    def test_holder_never_reports(self):
        calls, err, holder = self.run_session("")
        self.assertIn("timed out", err)
        self.assertEqual(calls, [("kill", "-TERM", "4242")])
        self.assertIsNotNone(holder.returncode)

    def test_holder_ignores_term(self):
        calls, _, holder = self.run_session("", ignores_term=True)
        self.assertEqual(calls, [("kill", "-TERM", "4242"), ("pkill", "-KILL", "-P", "4242")])
        self.assertIsNotNone(holder.returncode)

    def test_holder_already_dead(self):
        calls, err, _ = self.run_session("", exited=1)
        self.assertIn("exited with code 1", err)
        self.assertEqual(calls, [])

    def test_signal_during_cleanup_waits(self):
        steps = []

        def slow(self):
            steps.append("start")
            os.kill(os.getpid(), signal.SIGTERM)
            steps.append("end")

        def stop(*_):
            steps.append("signal")
        old = signal.signal(signal.SIGTERM, stop)
        try:
            with tempfile.TemporaryDirectory() as d, mock.patch.object(netns.Session, "_close", slow):
                netns.Session(d).close()
        finally:
            signal.signal(signal.SIGTERM, old)
        self.assertEqual(steps, ["start", "end", "signal"])

    def test_nothing_enters_an_unpinned_namespace(self):
        with tempfile.TemporaryDirectory() as d, mock.patch.object(netns, "sudo") as sudo:
            s = netns.Session(d)
            for act in (lambda: s.root("nft", "x"), lambda: s.spawn(["true"], "x.log"), lambda: s.cut(["192.0.2.1"])):
                self.assertRaises(RuntimeError, act)
            sudo.assert_not_called()


class Kill(unittest.TestCase):
    def kill(self, inode, table):
        """table: pid -> successive answers for its namespace link"""
        sent = []
        answers = {k: list(v) for k, v in table.items()}

        def netns_of(pid):
            seq = answers.get(str(pid), [None])
            return seq.pop(0) if len(seq) > 1 else seq[0]
        with mock.patch.object(nskill, "netns_of", netns_of), \
                mock.patch.object(nskill.os, "listdir", lambda p: list(table)), \
                mock.patch.object(nskill.os, "pidfd_open", lambda pid: pid), \
                mock.patch.object(nskill.os, "close", lambda fd: None), \
                mock.patch.object(nskill.signal, "pidfd_send_signal", lambda fd, sig: sent.append(fd)):
            try:
                nskill.kill_members(inode)
            except SystemExit as e:
                return sent, str(e)
        return sent, None

    def test_refuses_host_empty_and_unknown(self):
        table = {"1": [HOST], "self": [HOST], "50": [HOST], "51": [None], "52": [""]}
        for inode in (HOST, "", None, "net:[]", "mnt:[5]"):
            sent, err = self.kill(inode, table)
            self.assertEqual(sent, [])
            self.assertIn("refusing", err)

    def test_refuses_when_pid_1_is_unreadable(self):
        self.assertEqual(self.kill(OTHER, {"1": [None], "50": [OTHER]})[0], [])

    def test_kills_members_only(self):
        sent, err = self.kill(OTHER, {"1": [HOST], "self": [HOST], "50": [OTHER], "51": [HOST], "52": ["net:[2]"]})
        self.assertEqual((sent, err), ([50], None))

    def test_pid_reused_between_the_two_checks(self):
        self.assertEqual(self.kill(OTHER, {"1": [HOST], "self": [HOST], "50": [OTHER, HOST]})[0], [])


if __name__ == "__main__":
    unittest.main()
