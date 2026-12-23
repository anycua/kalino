"""Whose computer a host is, by its name or address in a URL."""
from __future__ import annotations

import ipaddress

HOME = (".local", ".lan", ".home.arpa")          # what a home network ends its own names in


def here(host: str) -> bool:
    """This computer."""
    try:
        return ipaddress.ip_address(host).is_loopback
    except ValueError:
        return host == "localhost"


def nearby(host: str) -> bool:
    """This computer, or one on the user's own network: by an address that is not the internet's, or by a name with no
    domain, or a home network's."""
    try:
        return not ipaddress.ip_address(host).is_global
    except ValueError:
        return bool(host) and ("." not in host or host.endswith(HOME))
