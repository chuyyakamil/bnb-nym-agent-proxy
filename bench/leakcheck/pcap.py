"""Just enough pcap decoding for the leak check. Stdlib only, Ethernet link type."""
import ipaddress
import struct
from dataclasses import dataclass, field


@dataclass
class Packet:
    ts: float
    proto: str
    src: str = ""
    dst: str = ""
    sport: int = 0
    dport: int = 0
    flags: int = 0
    payload: bytes = b""
    length: int = 0


def read(path):
    with open(path, "rb") as fh:
        head = fh.read(24)
        if len(head) < 24:
            return
        magic = head[:4]
        if magic in (b"\xd4\xc3\xb2\xa1", b"\x4d\x3c\xb2\xa1"):
            end = "<"
        elif magic in (b"\xa1\xb2\xc3\xd4", b"\xa1\xb2\x3c\x4d"):
            end = ">"
        else:
            raise ValueError("not a pcap file: %s" % path)
        div = 1e9 if magic in (b"\x4d\x3c\xb2\xa1", b"\xa1\xb2\x3c\x4d") else 1e6
        if struct.unpack(end + "I", head[20:24])[0] != 1:
            raise ValueError("expected Ethernet frames")
        while True:
            rec = fh.read(16)
            if len(rec) < 16:
                return
            sec, frac, caplen, wire = struct.unpack(end + "IIII", rec)
            data = fh.read(caplen)
            if len(data) < caplen:
                return
            yield decode(sec + frac / div, data, wire)


def decode(ts, frame, wire):
    etype = struct.unpack("!H", frame[12:14])[0] if len(frame) >= 14 else 0
    body = frame[14:]
    try:
        if etype == 0x0806:
            return Packet(ts, "arp", length=wire)
        if etype == 0x0800:
            ihl = (body[0] & 15) * 4
            total = struct.unpack("!H", body[2:4])[0]
            src = str(ipaddress.ip_address(body[12:16]))
            dst = str(ipaddress.ip_address(body[16:20]))
            # total is 0 on segmentation offload frames
            l4 = body[ihl:total or None]
            if struct.unpack("!H", body[6:8])[0] & 0x1FFF:
                return Packet(ts, "ipfrag", src, dst, length=wire)
            return _l4(ts, body[9], src, dst, l4, wire)
        if etype == 0x86DD:
            src = str(ipaddress.ip_address(body[8:24]))
            dst = str(ipaddress.ip_address(body[24:40]))
            nxt, rest = body[6], body[40:]
            while nxt in (0, 43, 60):
                nxt, rest = rest[0], rest[(rest[1] + 1) * 8:]
            return _l4(ts, nxt, src, dst, rest, wire)
    except (IndexError, struct.error, ValueError):
        return Packet(ts, "malformed", length=wire)
    return Packet(ts, "ether-0x%04x" % etype, length=wire)


def _l4(ts, num, src, dst, data, wire):
    if num == 6:
        sport, dport = struct.unpack("!HH", data[:4])
        return Packet(ts, "tcp", src, dst, sport, dport, data[13], data[(data[12] >> 4) * 4:], wire)
    if num == 17:
        sport, dport = struct.unpack("!HH", data[:4])
        return Packet(ts, "udp", src, dst, sport, dport, 0, data[8:], wire)
    if num in (1, 58):
        return Packet(ts, "icmp" if num == 1 else "icmp6", src, dst, sport=data[0], length=wire)
    return Packet(ts, "ip-%d" % num, src, dst, length=wire)


def _name(msg, off, depth=0):
    labels = []
    while True:
        n = msg[off]
        if n == 0:
            return ".".join(labels), off + 1
        if n & 0xC0:
            if depth > 10:
                raise ValueError("dns pointer loop")
            ptr = struct.unpack("!H", msg[off:off + 2])[0] & 0x3FFF
            tail = _name(msg, ptr, depth + 1)[0]
            return ".".join(labels + [tail]), off + 2
        labels.append(msg[off + 1:off + 1 + n].decode("ascii", "replace").lower())
        off += 1 + n


def dns(payload):
    """Return (question names, [(owner, address)]) or None if this is not DNS."""
    try:
        qd, an = struct.unpack("!HH", payload[4:8])
        if not 1 <= qd <= 4:
            return None
        off, names, answers = 12, [], []
        for _ in range(qd):
            name, off = _name(payload, off)
            names.append(name)
            off += 4
        for _ in range(an):
            _, off = _name(payload, off)
            rtype, _, _, size = struct.unpack("!HHIH", payload[off:off + 10])
            data = payload[off + 10:off + 10 + size]
            off += 10 + size
            if (rtype, size) in ((1, 4), (28, 16)):
                answers.append((names[0], str(ipaddress.ip_address(data))))
        return names, answers
    except (IndexError, struct.error, ValueError):
        return None


def sni(data):
    """Server name from a TLS ClientHello at the start of a TCP stream."""
    try:
        if data[0] != 0x16 or data[5] != 1:
            return None
        off = 43
        off += 1 + data[off]
        off += 2 + struct.unpack("!H", data[off:off + 2])[0]
        off += 1 + data[off]
        end = off + 2 + struct.unpack("!H", data[off:off + 2])[0]
        off += 2
        while off < end:
            etype, size = struct.unpack("!HH", data[off:off + 4])
            if etype == 0:
                n = struct.unpack("!H", data[off + 7:off + 9])[0]
                return data[off + 9:off + 9 + n].decode("ascii", "replace").lower()
            off += 4 + size
    except (IndexError, struct.error):
        pass
    return None


@dataclass
class Flow:
    proto: str
    local: tuple
    remote: tuple
    first: float
    packets_out: int = 0
    packets_in: int = 0
    bytes: int = 0
    names: set = field(default_factory=set)
    sni: str = None
    established: bool = False
    head: bytes = b""


def flows(packets, local_addrs):
    """Group TCP and UDP packets into flows keyed from the captured namespace's side."""
    table, other, resolved = {}, [], {}
    for p in packets:
        if p.proto not in ("tcp", "udp"):
            other.append(p)
            continue
        out = p.src in local_addrs
        local, remote = ((p.src, p.sport), (p.dst, p.dport)) if out else ((p.dst, p.dport), (p.src, p.sport))
        f = table.setdefault((p.proto, local, remote), Flow(p.proto, local, remote, p.ts))
        f.bytes += p.length
        if out:
            f.packets_out += 1
            if p.proto == "tcp" and len(f.head) < 8192:
                f.head += p.payload
        else:
            f.packets_in += 1
            f.established |= p.proto == "tcp" and p.flags & 0x12 == 0x12
        if remote[1] == 53:
            msg = dns(p.payload[2:] if p.proto == "tcp" else p.payload)
            if msg:
                f.names.update(msg[0])
                for name, addr in msg[1]:
                    resolved.setdefault(addr, set()).add(name)
    for f in table.values():
        f.sni = sni(f.head)
    return list(table.values()), other, resolved
