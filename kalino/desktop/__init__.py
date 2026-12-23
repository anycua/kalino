"""Screens the assistant drives: a Mac through its resident agent, an Ubuntu desktop through OSWorld's in-guest
server, and this machine's own desktop."""
import urllib.request

# An agent is on this machine, or at this end of a tunnel: it is reached past whatever proxy the user's environment
# names for the rest of the network.
DIRECT = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def lacks(health: dict, voice: bool) -> list[str]:
    """The permissions an agent still needs by its /health: the microphone's only when it is to be listened to."""
    return [p for p in health.get("missing") or [] if voice or p != "microphone"]


def offers(desktop, name: str) -> bool:
    """Whether `desktop` does `name`, one of the methods a desktop may have beyond observe, focused_id and execute:
    it has the method, and one that knows what its agent serves (serves) says the agent serves it."""
    if not callable(getattr(desktop, name, None)):
        return False
    serves = getattr(desktop, "serves", None)
    return serves(name) if callable(serves) else True
