"""Read-only SMB2 and SFTP smoke tests against loopback fixtures.

Usage: python3 tests/compatibility-network.py target/debug/coffee
Uses ffmpeg, OpenSSH's ssh-agent/ssh-keygen, impacket and paramiko.
"""

import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import threading
import time

from impacket.smbserver import SimpleSMBServer
import paramiko


def smoke(binary, url, env=None):
    return subprocess.run(
        [binary, "--smoke-test", url], env=env, timeout=16, text=True, capture_output=True
    )


def decoded(result):
    assert result.returncode == 0 and "160 × 96" in result.stdout, (
        result.returncode, result.stdout, result.stderr
    )


def smb(binary, root):
    with socket.socket() as reserved:
        reserved.bind(("127.0.0.1", 0))
        port = reserved.getsockname()[1]
    server = SimpleSMBServer(listenAddress="127.0.0.1", listenPort=port)
    server.addShare("media", str(root / "media"), "Coffee test fixture", readOnly="yes")
    server.setSMB2Support(True)
    threading.Thread(target=server.start, daemon=True).start()
    try:
        decoded(smoke(binary, f"smb://127.0.0.1:{port}/media/Clip%20A.mp4"))
    finally:
        server.stop()


def sftp(binary, root):
    key_file = root / "fixture-key"
    subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key_file], check=True)
    public_key = key_file.with_suffix(".pub").read_text().split()[1]
    server_key = paramiko.RSAKey.generate(2048)

    class Server(paramiko.ServerInterface):
        def check_auth_publickey(self, username, key):
            if username == "fixture" and key.get_base64() == public_key:
                return paramiko.AUTH_SUCCESSFUL
            return paramiko.AUTH_FAILED

        def get_allowed_auths(self, username):
            return "publickey"

        def check_channel_request(self, kind, _channel):
            if kind == "session":
                return paramiko.OPEN_SUCCEEDED
            return paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    class Share(paramiko.SFTPServerInterface):
        def open(self, path, flags, _attr):
            if path != "/Clip A.mp4" or flags & (os.O_WRONLY | os.O_RDWR):
                return paramiko.SFTP_PERMISSION_DENIED
            handle = paramiko.SFTPHandle(flags)
            handle.readfile = (root / "media/Clip A.mp4").open("rb")
            handle.stat = lambda: paramiko.SFTPAttributes.from_stat(
                os.fstat(handle.readfile.fileno())
            )
            return handle

    def session(connection):
        with paramiko.Transport(connection) as transport:
            transport.add_server_key(server_key)
            transport.set_subsystem_handler("sftp", paramiko.SFTPServer, Share)
            try:
                transport.start_server(server=Server())
            except (EOFError, OSError):
                return
            while transport.is_active():
                time.sleep(0.02)

    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        port = listener.getsockname()[1]

        def serve():
            for _ in range(4):
                try:
                    connection, _ = listener.accept()
                except OSError:
                    break
                threading.Thread(target=session, args=(connection,), daemon=True).start()

        threading.Thread(target=serve, daemon=True).start()
        known_hosts = root / "known_hosts"
        agent_socket = root / "agent"
        env = dict(os.environ, SSH_AUTH_SOCK=str(agent_socket), COFFEE_SFTP_KNOWN_HOSTS=str(known_hosts))
        agent = subprocess.Popen(["ssh-agent", "-D", "-a", agent_socket], stdout=subprocess.DEVNULL)
        try:
            for _ in range(100):
                if agent_socket.is_socket():
                    break
                time.sleep(0.02)
            subprocess.run(["ssh-add", key_file], env=env, check=True, capture_output=True)
            url = f"sftp://fixture@127.0.0.1:{port}/Clip%20A.mp4"
            known_hosts.write_text("")
            result = smoke(binary, url, env)
            assert result.returncode == 1 and "known_hosts" in result.stderr, (
                result.returncode, result.stdout, result.stderr
            )
            known_hosts.write_text(f"[127.0.0.1]:{port} {server_key.get_name()} {server_key.get_base64()}\n")
            decoded(smoke(binary, url, env))
        finally:
            agent.terminate()
            agent.wait(timeout=5)


if __name__ == "__main__":
    binary = Path(sys.argv[1]).resolve()
    with tempfile.TemporaryDirectory(prefix="coffee-shares-") as name:
        root = Path(name)
        (root / "media").mkdir()
        subprocess.run(
            ["ffmpeg", "-v", "error", "-f", "lavfi", "-i", "color=blue:s=160x96:r=12:d=2",
             "-c:v", "mpeg4", "-threads", "1", root / "media/Clip A.mp4"], check=True
        )
        smb(binary, root)
        print("Decoded a clip from a read-only SMB2 share")
        sftp(binary, root)
        print("Rejected an unknown SFTP host and decoded a clip from a verified host")
