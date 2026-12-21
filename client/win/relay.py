"""A way into the Windows agent from WSL, for when WSL cannot reach Windows' loopback address (the mirrored network
behind its firewall): it listens on a Unix socket in WSL (or a port, where WSL's own loopback works) and, for each
connection, runs the agent with --pipe, which joins its standard input and output to the agent's port on Windows.
The core reaches it through an ssh tunnel to the socket: ssh -N -L 18766:/path/of/the.sock wsl-host.

    python3 client/win/relay.py [--listen ~/.cache/kalino/win-agent.sock | 28766] [--port 28765] [--exe PATH]
"""
import argparse
import os
import socket
import subprocess
import threading


def default_exe() -> str:
    """The agent where it is installed: %LOCALAPPDATA%\\Kalino\\kalino-agent.exe, as a WSL path."""
    local = subprocess.run(["/mnt/c/Windows/System32/cmd.exe", "/c", "echo %LOCALAPPDATA%"], capture_output=True, text=True,
                           stdin=subprocess.DEVNULL, cwd="/mnt/c").stdout.strip()
    path = subprocess.run(["wslpath", "-u", local], capture_output=True, text=True).stdout.strip()
    return os.path.join(path, "Kalino", "kalino-agent.exe")


def relay(conn: socket.socket, exe: str, port: int) -> None:
    p = subprocess.Popen([exe, "--pipe", str(port)], stdin=subprocess.PIPE, stdout=subprocess.PIPE, bufsize=0,
                         cwd="/mnt/c")

    def up():
        try:
            while data := conn.recv(65536):
                p.stdin.write(data)
        except OSError:
            pass
        finally:
            try:
                p.stdin.close()
            except OSError:
                pass

    threading.Thread(target=up, daemon=True).start()
    try:
        while data := os.read(p.stdout.fileno(), 65536):
            conn.sendall(data)
    except OSError:
        pass
    finally:
        conn.close()
        p.kill()
        p.wait()


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--listen", default="~/.cache/kalino/win-agent.sock",
                    help="a Unix socket's path, or a port on WSL's loopback address")
    ap.add_argument("--port", type=int, default=28765, help="the agent's port on Windows")
    ap.add_argument("--exe", default="", help="the agent's .exe as a WSL path")
    a = ap.parse_args()
    exe = a.exe or default_exe()
    if a.listen.isdigit():
        server = socket.socket()
        server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        server.bind(("127.0.0.1", int(a.listen)))
        where = f"127.0.0.1:{a.listen}"
    else:
        where = os.path.expanduser(a.listen)
        os.makedirs(os.path.dirname(where), mode=0o700, exist_ok=True)
        if os.path.exists(where):
            os.unlink(where)
        server = socket.socket(socket.AF_UNIX)
        server.bind(where)
        os.chmod(where, 0o600)
    server.listen(16)
    print(f"relaying {where} to the agent's 127.0.0.1:{a.port} on Windows through {exe}", flush=True)
    while True:
        conn, _ = server.accept()
        if conn.family == socket.AF_INET:
            conn.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        threading.Thread(target=relay, args=(conn, exe, a.port), daemon=True).start()


if __name__ == "__main__":
    main()
