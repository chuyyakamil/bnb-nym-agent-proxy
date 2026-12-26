"""SIGKILL every process in one network namespace. Run as root: nskill.py 'net:[INODE]'

Refuses the namespace of pid 1 and its own. A pidfd is taken before the namespace is compared,
so a pid that is reused in between cannot be hit.
"""
import os
import re
import signal
import sys


def netns_of(pid):
    try:
        return os.readlink("/proc/%s/ns/net" % pid)
    except OSError:
        return None


def protected(inode, host):
    """host is the namespace of pid 1, which only root can read. Unknown counts as protected."""
    return not re.fullmatch(r"net:\[\d+\]", inode or "") or not host or inode in (host, netns_of("self"))


def kill_members(inode):
    if protected(inode, netns_of(1)):
        raise SystemExit("nskill: refusing to act on %r" % inode)
    for pid in sorted(int(p) for p in os.listdir("/proc") if p.isdigit()):
        if netns_of(pid) != inode:
            continue
        try:
            fd = os.pidfd_open(pid)
        except OSError:
            continue
        try:
            if netns_of(pid) == inode and not protected(inode, netns_of(1)):
                signal.pidfd_send_signal(fd, signal.SIGKILL)
        except ProcessLookupError:
            pass
        finally:
            os.close(fd)


if __name__ == "__main__":
    kill_members(sys.argv[1])
