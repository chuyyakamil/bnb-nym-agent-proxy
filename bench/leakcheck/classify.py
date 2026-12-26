"""Classify every packet a capture holds. Anything not recognised is a failure."""
import ipaddress
import json
from collections import Counter
from pathlib import Path

from . import pcap

HOSTS = json.loads((Path(__file__).resolve().parent.parent / "hosts.json").read_text())

REASONS = {
    "nym_gateway": "Entry gateway link. It is the first hop of the tunnel, so it cannot itself be inside the tunnel.",
    "nym_api": "Directory lookup (topology, gateway list) needed before a tunnel exists.",
    "dns_nym": "Name lookup for a Nym host before the tunnel exists. The resolver learns that Nym is used.",
    "dns_encrypted": "Encrypted DNS to a public resolver. The queried names are not visible to this check.",
}
LEAKS = ("leak_dns", "leak_protected_host", "unexpected")


def _in(name, group):
    return any(name == h or name.endswith("." + h) for h in HOSTS[group])


def is_protected(name):
    return _in(name, "protected")


def _wire_name(host):
    return b"".join(bytes([len(p)]) + p.encode() for p in host.split("."))


def classify(path, local_addrs, nym_ips, nym_names=(), protected_ips=()):
    packets = list(pcap.read(path))
    flows, other, resolved = pcap.flows(packets, local_addrs)
    rows = []
    for f in flows:
        ip, port = f.remote
        names = {f.sni} if f.sni else set(resolved.get(ip, ()))
        if port == 53:
            bad = [n for n in f.names
                   if not _in(n, "nym_api") and not _in(n, "doh_resolvers") and n not in nym_names]
            protected = [n for n in bad if _in(n, "protected")]
            # a port 53 flow we cannot parse counts as unexpected
            cls = "leak_dns" if protected else "unexpected" if bad or not f.names else "dns_nym"
            names = f.names
        elif any(_in(n, "protected") for n in names) or ip in protected_ips:
            cls = "leak_protected_host"
        elif ip in nym_ips:
            cls = "nym_gateway"
        elif any(_in(n, "nym_api") for n in names):
            cls = "nym_api"
        elif any(_in(n, "doh_resolvers") for n in names) or (ip in HOSTS["resolver_ips"] and port in (443, 853)):
            cls = "dns_encrypted"
        else:
            cls = "unexpected"
        rows.append({
            "class": cls, "proto": f.proto, "remote": ip, "port": port, "names": sorted(names),
            "packets": f.packets_out + f.packets_in, "bytes": f.bytes, "established": f.established,
            "first_ts": f.first,
        })
    counts = Counter()
    for r in rows:
        counts[r["class"]] += r["packets"]
    for p in other:
        if p.proto == "arp":
            counts["kernel_arp"] += 1
        elif p.proto == "icmp6" and p.sport in (133, 134, 135, 136, 143):
            counts["kernel_ndp"] += 1
        elif p.proto in ("icmp", "icmp6") and p.src in local_addrs and p.sport in (1, 3):
            counts["kernel_unreachable"] += 1
        else:
            counts["unexpected"] += 1
            rows.append({"class": "unexpected", "proto": p.proto, "remote": p.dst, "port": 0, "names": [],
                         "packets": 1, "bytes": p.length, "established": False, "first_ts": p.ts})
    # second opinion that does not depend on the parser above
    raw = Path(path).read_bytes()
    low = raw.lower()
    byte_hits = [h for h in HOSTS["protected"] if h.encode() in low or _wire_name(h) in low]
    leaks = [r for r in rows if r["class"] in LEAKS]
    return {
        "packets_total": len(packets), "packets_by_class": dict(counts), "flows": rows, "leaks": leaks,
        "protected_names_in_bytes": byte_hits, "clean": bool(packets) and not leaks and not byte_hits,
    }


def nym_directory(described):
    """(addresses, hostnames) from the Nym API's node listings."""
    ips, names = set(), set()

    def add(item):
        try:
            ips.add(str(ipaddress.ip_address(item)))
        except ValueError:
            if isinstance(item, str) and "." in item:
                names.add(item.strip().lower().rstrip("."))

    def walk(v):
        if isinstance(v, dict):
            for k, x in v.items():
                if k in ("ip_address", "ip_addresses", "host", "hostname") and x:
                    for item in x if isinstance(x, list) else [x]:
                        if not isinstance(item, dict):
                            add(item)
                walk(x)
        elif isinstance(v, list):
            for x in v:
                walk(x)

    walk(described)
    return ips, names
