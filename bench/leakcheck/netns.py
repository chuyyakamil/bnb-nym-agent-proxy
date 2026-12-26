"""Run a command in a private network namespace and capture everything that leaves it.

Needs root for the namespace, tcpdump and pasta (package passt). The host firewall is not
touched: pasta forwards through ordinary sockets, and the nft rules added by cut() live and
die with the namespace.
"""
import os
import shutil
import signal
import subprocess
import time
from pathlib import Path

from . import nskill

HERE = Path(__file__).resolve().parent
IFACE = "bench0"
STOP_SIGNALS = (signal.SIGINT, signal.SIGTERM, signal.SIGHUP)
RESOLVERS = "nameserver 1.1.1.1\nnameserver 9.9.9.9\n"
V6_ADDR, V6_GW = "2001:db8:77::2", "2001:db8:77::1"


def find_pasta():
    for cand in (os.environ.get("PASTA"), shutil.which("pasta"),
                 str(HERE.parent / "tools/passt/usr/bin/pasta"), str(HERE.parent.parent / "tools/passt/usr/bin/pasta")):
        if cand and Path(cand).exists():
            return cand
    raise SystemExit("pasta not found: install the passt package or set PASTA=/path/to/pasta")


def sudo(*args, **kw):
    return subprocess.run(["sudo", "-n", *args], check=kw.pop("check", True), capture_output=True, text=True, **kw)


class Session:
    def __init__(self, rundir, ipv6=False):
        self.dir = Path(rundir).resolve()
        self.dir.mkdir(parents=True, exist_ok=True)
        self.pcap = self.dir / "capture.pcap"
        self.ipv6 = ipv6
        self.local = set()
        self.procs = []
        self.stopped = False
        self.inode = None
        self.ns = {}

    def __enter__(self):
        try:
            self._start()
        except BaseException:
            self.close()
            raise
        return self

    def __exit__(self, *exc):
        self.close()

    def _start(self):
        resolv = self.dir / "resolv.conf"
        resolv.write_text(RESOLVERS)
        pidfile = self.dir / "ns.pid"
        pidfile.unlink(missing_ok=True)
        # /etc/resolv.conf is a symlink to the systemd stub, which the namespace cannot reach
        script = ('ip link set lo up; mount --bind "$1" "$(readlink -f /etc/resolv.conf)"; '
                  'echo "$$ $(readlink /proc/self/ns/net)" > "$2"; exec sleep infinity')
        # The namespace must belong to a user namespace this uid owns, or pasta cannot join it.
        # Ambient CAP_SYS_ADMIN gets past Ubuntu's AppArmor limit on creating one.
        self.holder = subprocess.Popen(
            ["sudo", "-n", "setpriv", "--reuid", str(os.getuid()), "--regid", str(os.getgid()), "--clear-groups",
             "--inh-caps", "+sys_admin", "--ambient-caps", "+sys_admin",
             "unshare", "--user", "--map-root-user", "--net", "--mount", "--propagation", "private",
             "sh", "-c", script, "sh", str(resolv), str(pidfile)], start_new_session=True)
        self._wait(lambda: self._holder_alive() and pidfile.exists() and len(pidfile.read_text().split()) == 2,
                   "namespace")
        self._pin(*pidfile.read_text().split())
        self.pasta_pid = self.dir / "pasta.pid"
        self.pasta_pid.unlink(missing_ok=True)
        out = open(self.dir / "pasta.log", "w")
        self.pasta = subprocess.Popen(
            [find_pasta(), "-f", "--config-net", "-4", "-I", IFACE, "-t", "none", "-u", "none",
             "-T", "none", "-U", "none", "--no-map-gw", "--userns", "/proc/%s/ns/user" % self.pid,
             "--netns", "/proc/%s/ns/net" % self.pid], stdout=out, stderr=out, start_new_session=True)
        self._wait(lambda: self._addr(), "pasta interface")
        if self.ipv6:
            # No IPv6 uplink here, so give the namespace a route to nowhere: attempts still hit the capture.
            for cmd in (["ip", "-6", "addr", "add", V6_ADDR + "/64", "dev", IFACE, "nodad"],
                        ["ip", "-6", "neigh", "add", V6_GW, "lladdr", "02:00:00:00:00:01", "dev", IFACE],
                        ["ip", "-6", "route", "add", "default", "via", V6_GW, "dev", IFACE]):
                self.root(*cmd)
            self._addr()
        self.root("nft", "add table inet bench; add chain inet bench in { type filter hook input priority 0; }; "
                  "add set inet bench cut4 { type ipv4_addr; }; add set inet bench cut6 { type ipv6_addr; }; "
                  "add rule inet bench in ip saddr @cut4 drop; add rule inet bench in ip6 saddr @cut6 drop")
        dump_log = open(self.dir / "tcpdump.log", "w")
        self.dump = subprocess.Popen(["sudo", "-n", *self._enter("net"), "tcpdump", "-i", IFACE, "-s", "0",
                                      "-U", "-Z", "root", "-w", str(self.pcap)], stderr=dump_log, stdout=dump_log, start_new_session=True)
        self._wait(lambda: "listening on" in (self.dir / "tcpdump.log").read_text(), "tcpdump")

    def _holder_alive(self):
        if self.holder.poll() is not None:
            raise RuntimeError("namespace holder exited with code %s" % self.holder.returncode)
        return True

    def _pin(self, pid, reported):
        """Open the namespaces once. The descriptors keep them alive, so neither the pid nor the inode can be reused."""
        self.pid = pid
        for kind in ("net", "mnt"):
            self.ns[kind] = os.open("/proc/%s/ns/%s" % (pid, kind), os.O_RDONLY)
        inode = "net:[%d]" % os.fstat(self.ns["net"]).st_ino
        host = sudo("readlink", "/proc/1/ns/net").stdout.strip()
        if inode != reported or nskill.protected(inode, host):
            raise RuntimeError("no private network namespace")
        self.inode = inode

    def _enter(self, *kinds):
        if not self.inode:
            raise RuntimeError("no private network namespace")
        opts = {"net": "--net", "mnt": "--mount"}
        return ["nsenter"] + ["%s=/proc/%d/fd/%d" % (opts[k], os.getpid(), self.ns[k]) for k in kinds]

    def _addr(self):
        out = self.root("ip", "-o", "addr", "show", "dev", IFACE, check=False).stdout.split("\n")
        self.local = {line.split()[3].split("/")[0] for line in out if line.strip()}
        return any(":" not in a for a in self.local)

    @staticmethod
    def _wait(cond, what, seconds=15):
        end = time.time() + seconds
        while time.time() < end:
            if cond():
                return
            time.sleep(0.1)
        raise RuntimeError("timed out waiting for " + what)

    def root(self, *cmd, check=True):
        return sudo(*self._enter("net"), *cmd, check=check)

    def spawn(self, cmd, log, env=None, cwd=None):
        """Start cmd inside the namespace as the calling user."""
        full = ["sudo", "-n", *self._enter("net", "mnt"), "setpriv", "--reuid", str(os.getuid()),
                "--regid", str(os.getgid()), "--clear-groups", "--no-new-privs", "env",
                "-C", str(cwd or self.dir), "HOME=" + os.environ["HOME"]]
        full += ["%s=%s" % kv for kv in (env or {}).items()] + list(cmd)
        fh = open(self.dir / log, "w")
        p = subprocess.Popen(full, stdout=fh, stderr=subprocess.STDOUT, start_new_session=True)
        self.procs.append(p)
        return p

    def cut(self, addrs):
        """Drop replies from addrs. Outgoing attempts stay visible to the capture."""
        v4 = [a for a in addrs if ":" not in a]
        v6 = [a for a in addrs if ":" in a]
        for name, group in (("cut4", v4), ("cut6", v6)):
            if group:
                self.root("nft", "add element inet bench %s { %s }" % (name, ", ".join(sorted(group))))

    def close(self):
        """Signals that arrive during cleanup wait until it is done."""
        if self.stopped:
            return
        self.stopped = True
        late = []
        old = {sig: signal.signal(sig, lambda n, _: late.append(n)) for sig in STOP_SIGNALS}
        try:
            self._close()
        finally:
            for sig, handler in old.items():
                signal.signal(sig, handler)
        if late:
            os.kill(os.getpid(), late[0])

    def _close(self):
        if hasattr(self, "dump"):
            time.sleep(1)
            sudo("pkill", "-INT", "-P", str(self.dump.pid), check=False)
            try:
                self.dump.wait(5)
            except subprocess.TimeoutExpired:
                pass
        if self.inode:
            # twice: a command may still be entering the namespace during the first pass
            for _ in range(2):
                sudo("python3", "-I", str(HERE / "nskill.py"), self.inode, check=False)
                time.sleep(0.3)
        elif hasattr(self, "holder"):
            self._stop_holder()
        for p in self.procs + [getattr(self, "pasta", None), getattr(self, "holder", None)]:
            if p:
                try:
                    p.wait(5)
                except subprocess.TimeoutExpired:
                    sudo("kill", "-%d" % signal.SIGKILL, str(p.pid), check=False)
        if self.pcap.exists():
            sudo("chown", "%d:%d" % (os.getuid(), os.getgid()), str(self.pcap), check=False)
        while self.ns:
            os.close(self.ns.popitem()[1])

    def _stop_holder(self):
        """For a failure before the namespace was pinned. The pid is our own unreaped child, so it cannot be reused."""
        pid = str(self.holder.pid)
        # sudo passes TERM on to its command; KILL would orphan it
        for cmd in (["kill", "-TERM", pid], ["pkill", "-KILL", "-P", pid]):
            if self.holder.poll() is None:
                sudo(*cmd, check=False)
                try:
                    self.holder.wait(3)
                except subprocess.TimeoutExpired:
                    pass
