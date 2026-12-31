#!/usr/bin/env python3
"""Capture the exact official Minecraft 26.3 (Protocol 777) Configuration-phase wire payloads
from pinned generated/server.jar into abi/official_26_3_config_capture.json.gz.

Captures (with empty known packs so the official server transmits FULL network NBT):
  - server_jar_sha256 / packets_json_sha256 provenance
  - offered known packs (minecraft:select_known_packs)
  - enabled features (minecraft:update_enabled_features) + raw wire payload
  - all synchronized registries (minecraft:registry_data) in exact wire order:
    registry id, ordered entry names, raw wire payload (base64), raw SHA-256
  - all update_tags frames (minecraft:update_tags) raw wire payload (base64) + raw SHA-256
"""
from __future__ import annotations

import base64
import gzip
import hashlib
import json
import pathlib
import shutil
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time
import zlib
from typing import Any

PROTOCOL_VERSION = 777
EXPECTED_SERVER_SHA = "d052f14d7a173734fba553711e5b570162e2f2a313267ee31a21b975a679be64"
EXPECTED_PACKETS_SHA = "2f0486311f18b7d3ec232028f3bff82c657d2f0240d2d65a3df40408db926886"
PROBE_USERNAME = "ArrowCfgCap"


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def reserve_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return int(s.getsockname()[1])


def offline_uuid(name: str) -> bytes:
    raw = bytearray(hashlib.md5(f"OfflinePlayer:{name}".encode("utf-8")).digest())
    raw[6] = (raw[6] & 0x0F) | 0x30
    raw[8] = (raw[8] & 0x3F) | 0x80
    return bytes(raw)


def encode_varint(val: int) -> bytes:
    val &= 0xFFFFFFFF
    out = bytearray()
    while True:
        b = val & 0x7F
        val >>= 7
        if val:
            out.append(b | 0x80)
        else:
            out.append(b)
            return bytes(out)


def encode_string(s: str) -> bytes:
    b = s.encode("utf-8")
    return encode_varint(len(b)) + b


class WireReader:
    def __init__(self, buf: bytes) -> None:
        self.buf = buf
        self.off = 0

    def take(self, n: int) -> bytes:
        if self.off + n > len(self.buf):
            raise EOFError("short read")
        out = self.buf[self.off : self.off + n]
        self.off += n
        return out

    def u8(self) -> int:
        return self.take(1)[0]

    def bool(self) -> bool:
        return self.u8() != 0

    def varint(self) -> int:
        num = 0
        for shift in range(0, 35, 7):
            b = self.u8()
            num |= (b & 0x7F) << shift
            if (b & 0x80) == 0:
                if num & 0x80000000:
                    num -= 0x100000000
                return num
        raise ValueError("varint too long")

    def string(self) -> str:
        n = self.varint()
        return self.take(n).decode("utf-8")

    def skip_nbt_payload(self, tag_type: int) -> None:
        if tag_type == 0:
            return
        if tag_type == 1:
            self.take(1)
        elif tag_type == 2:
            self.take(2)
        elif tag_type == 3 or tag_type == 5:
            self.take(4)
        elif tag_type == 4 or tag_type == 6:
            self.take(8)
        elif tag_type == 7:
            ln = struct.unpack(">i", self.take(4))[0]
            self.take(ln)
        elif tag_type == 8:
            ln = struct.unpack(">H", self.take(2))[0]
            self.take(ln)
        elif tag_type == 9:
            elem_type = self.u8()
            ln = struct.unpack(">i", self.take(4))[0]
            for _ in range(max(0, ln)):
                self.skip_nbt_payload(elem_type)
        elif tag_type == 10:
            while True:
                t = self.u8()
                if t == 0:
                    break
                name_len = struct.unpack(">H", self.take(2))[0]
                self.take(name_len)
                self.skip_nbt_payload(t)
        elif tag_type == 11:
            ln = struct.unpack(">i", self.take(4))[0]
            self.take(ln * 4)
        elif tag_type == 12:
            ln = struct.unpack(">i", self.take(4))[0]
            self.take(ln * 8)
        else:
            raise ValueError(f"unknown NBT tag type {tag_type}")

    def skip_network_nbt(self) -> None:
        t = self.u8()
        if t == 0:
            return
        # Protocol 764+ network root tag omits root name
        self.skip_nbt_payload(t)


def parse_registry_entry_names(payload: bytes) -> tuple[str, list[str]]:
    r = WireReader(payload)
    reg_id = r.string()
    count = r.varint()
    entries: list[str] = []
    for _ in range(count):
        entries.append(r.string())
        has_data = r.bool()
        if has_data:
            r.skip_network_nbt()
    if r.off != len(payload):
        raise ValueError(f"registry_data trailing bytes for {reg_id}: {len(payload) - r.off}")
    return reg_id, entries


class WireClient:
    def __init__(self, host: str, port: int, timeout: float = 20.0) -> None:
        self.sock = socket.create_connection((host, port), timeout=timeout)
        self.sock.settimeout(timeout)
        self.compression_threshold: int | None = None

    def _recv_exact(self, n: int) -> bytes:
        buf = bytearray()
        while len(buf) < n:
            chunk = self.sock.recv(n - len(buf))
            if not chunk:
                raise EOFError("socket closed")
            buf.extend(chunk)
        return bytes(buf)

    def _recv_varint(self) -> int:
        num = 0
        for shift in range(0, 35, 7):
            b = self._recv_exact(1)[0]
            num |= (b & 0x7F) << shift
            if (b & 0x80) == 0:
                if num & 0x80000000:
                    num -= 0x100000000
                return num
        raise ValueError("varint too long")

    def send_packet(self, pid: int, payload: bytes) -> None:
        inner = encode_varint(pid) + payload
        if self.compression_threshold is None:
            frame = encode_varint(len(inner)) + inner
        elif len(inner) >= self.compression_threshold:
            comp = zlib.compress(inner)
            body = encode_varint(len(inner)) + comp
            frame = encode_varint(len(body)) + body
        else:
            body = encode_varint(0) + inner
            frame = encode_varint(len(body)) + body
        self.sock.sendall(frame)

    def recv_packet(self) -> tuple[int, bytes]:
        pkt_len = self._recv_varint()
        raw = self._recv_exact(pkt_len)
        r = WireReader(raw)
        if self.compression_threshold is not None:
            data_len = r.varint()
            rem = raw[r.off :]
            data = zlib.decompress(rem) if data_len > 0 else rem
            r = WireReader(data)
            pid = r.varint()
            return pid, data[r.off :]
        pid = r.varint()
        return pid, raw[r.off :]

    def close(self) -> None:
        try:
            self.sock.close()
        except OSError:
            pass


def load_packets(packets_path: pathlib.Path) -> tuple[dict[tuple[str, str, str], int], dict[tuple[str, str, int], str]]:
    data = json.loads(packets_path.read_text(encoding="utf-8"))
    by_name: dict[tuple[str, str, str], int] = {}
    by_id: dict[tuple[str, str, int], str] = {}
    for phase, dirs in data.items():
        for direction, entries in dirs.items():
            for name, obj in entries.items():
                pid = int(obj["protocol_id"])
                by_name[(phase, direction, name)] = pid
                by_id[(phase, direction, pid)] = name
    return by_name, by_id


def capture(repo: pathlib.Path) -> dict[str, Any]:
    jar_path = repo / "generated" / "server.jar"
    packets_path = repo / "generated" / "reports" / "packets.json"
    jar_sha = sha256_file(jar_path)
    pkt_sha = sha256_file(packets_path)
    if jar_sha != EXPECTED_SERVER_SHA:
        raise RuntimeError(f"server.jar SHA mismatch: {jar_sha}")
    if pkt_sha != EXPECTED_PACKETS_SHA:
        raise RuntimeError(f"packets.json SHA mismatch: {pkt_sha}")
    by_name, by_id = load_packets(packets_path)

    port = reserve_port()
    work = pathlib.Path(tempfile.mkdtemp(prefix="arrow_mc_cfg_cap_"))
    try:
        (work / "eula.txt").write_text("eula=true\n", encoding="utf-8")
        (work / "server.properties").write_text(
            "\n".join(
                [
                    "online-mode=false",
                    "white-list=false",
                    "enforce-whitelist=false",
                    "enforce-secure-profile=false",
                    f"server-port={port}",
                    "server-ip=127.0.0.1",
                    "level-type=minecraft\\:flat",
                    "generate-structures=false",
                    "spawn-protection=0",
                    "view-distance=4",
                    "simulation-distance=4",
                    "max-players=4",
                    "motd=Arrow-MC Config Capture",
                ]
            )
            + "\n",
            encoding="utf-8",
        )
        proc = subprocess.Popen(
            ["java", "-Xmx1536M", "-Xms512M", "-jar", str(jar_path), "--nogui"],
            cwd=str(work),
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            encoding="utf-8",
            errors="replace",
        )
        ready = threading.Event()
        lines: list[str] = []

        def reader() -> None:
            assert proc.stdout is not None
            for ln in proc.stdout:
                lines.append(ln.rstrip())
                if "Done (" in ln and "For help, type" in ln:
                    ready.set()

        t = threading.Thread(target=reader, daemon=True)
        t.start()
        if not ready.wait(timeout=90.0):
            proc.terminate()
            raise RuntimeError("official server.jar did not reach Done state:\n" + "\n".join(lines[-30:]))

        client = WireClient("127.0.0.1", port, timeout=20.0)
        try:
            hs = (
                encode_varint(PROTOCOL_VERSION)
                + encode_string("127.0.0.1")
                + struct.pack(">H", port)
                + encode_varint(2)
            )
            client.send_packet(by_name[("handshake", "serverbound", "minecraft:intention")], hs)
            hello = encode_string(PROBE_USERNAME) + offline_uuid(PROBE_USERNAME)
            client.send_packet(by_name[("login", "serverbound", "minecraft:hello")], hello)

            while True:
                pid, body = client.recv_packet()
                pname = by_id.get(("login", "clientbound", pid), f"unknown:{pid}")
                if pname == "minecraft:login_compression":
                    threshold = WireReader(body).varint()
                    client.compression_threshold = threshold if threshold >= 0 else None
                elif pname == "minecraft:login_finished":
                    client.send_packet(by_name[("login", "serverbound", "minecraft:login_acknowledged")], b"")
                    break
                elif pname == "minecraft:login_disconnect":
                    raise RuntimeError(f"login disconnect: {body!r}")

            client_info = (
                encode_string("en_us")
                + struct.pack(">b", 4)
                + encode_varint(0)
                + struct.pack(">?", True)
                + struct.pack(">B", 0x7F)
                + encode_varint(1)
                + struct.pack(">?", False)
                + struct.pack(">?", True)
                + encode_varint(0)
            )
            client.send_packet(by_name[("configuration", "serverbound", "minecraft:client_information")], client_info)

            known_packs_offered: list[dict[str, str]] = []
            enabled_features: list[str] = []
            enabled_features_payload_b64 = ""
            registries: list[dict[str, Any]] = []
            update_tags_payloads: list[dict[str, Any]] = []
            packet_order: list[str] = []

            while True:
                pid, body = client.recv_packet()
                pname = by_id.get(("configuration", "clientbound", pid), f"unknown:{pid}")
                packet_order.append(pname)
                if pname == "minecraft:select_known_packs":
                    r = WireReader(body)
                    cnt = r.varint()
                    for _ in range(cnt):
                        known_packs_offered.append(
                            {"namespace": r.string(), "id": r.string(), "version": r.string()}
                        )
                    # Reply with 0 known packs to capture full network NBT!
                    client.send_packet(
                        by_name[("configuration", "serverbound", "minecraft:select_known_packs")],
                        encode_varint(0),
                    )
                elif pname == "minecraft:update_enabled_features":
                    r = WireReader(body)
                    cnt = r.varint()
                    enabled_features = [r.string() for _ in range(cnt)]
                    enabled_features_payload_b64 = base64.b64encode(body).decode("ascii")
                elif pname == "minecraft:registry_data":
                    reg_id, entries = parse_registry_entry_names(body)
                    registries.append(
                        {
                            "registry": reg_id,
                            "entries": entries,
                            "wire_payload_sha256": sha256_bytes(body),
                            "wire_payload_len": len(body),
                            "wire_payload_b64": base64.b64encode(body).decode("ascii"),
                        }
                    )
                elif pname == "minecraft:update_tags":
                    update_tags_payloads.append(
                        {
                            "wire_payload_sha256": sha256_bytes(body),
                            "wire_payload_len": len(body),
                            "wire_payload_b64": base64.b64encode(body).decode("ascii"),
                        }
                    )
                elif pname == "minecraft:keep_alive":
                    client.send_packet(by_name[("configuration", "serverbound", "minecraft:keep_alive")], body)
                elif pname == "minecraft:ping":
                    client.send_packet(by_name[("configuration", "serverbound", "minecraft:pong")], body)
                elif pname == "minecraft:finish_configuration":
                    client.send_packet(
                        by_name[("configuration", "serverbound", "minecraft:finish_configuration")],
                        b"",
                    )
                    break
                elif pname == "minecraft:disconnect":
                    raise RuntimeError(f"config disconnect: {body!r}")
        finally:
            client.close()
            try:
                if proc.stdin:
                    proc.stdin.write("stop\n")
                    proc.stdin.flush()
                proc.wait(timeout=15)
            except Exception:
                proc.kill()

        return {
            "schema": "arrow-mc-official-26.3-config-capture-v1",
            "protocol_version": PROTOCOL_VERSION,
            "server_jar_sha256": jar_sha,
            "packets_json_sha256": pkt_sha,
            "known_packs_offered": known_packs_offered,
            "enabled_features": enabled_features,
            "enabled_features_wire_b64": enabled_features_payload_b64,
            "config_packet_order": packet_order,
            "registry_count": len(registries),
            "registries": registries,
            "update_tags": update_tags_payloads,
        }
    finally:
        for _ in range(10):
            try:
                shutil.rmtree(work)
                break
            except OSError:
                time.sleep(0.3)


def main() -> int:
    repo = pathlib.Path(__file__).resolve().parent.parent
    cap = capture(repo)
    raw_json = json.dumps(cap, indent=None, separators=(",", ":"), ensure_ascii=True).encode("utf-8")
    out_path = repo / "abi" / "official_26_3_config_capture.json.gz"
    with gzip.GzipFile(filename="", mode="wb", fileobj=out_path.open("wb"), mtime=0) as gz:
        gz.write(raw_json)
    gz_bytes = out_path.read_bytes()
    print(f"CAPTURE_OK registries={cap['registry_count']} update_tags={len(cap['update_tags'])} features={cap['enabled_features']}")
    print(f"  raw_json={len(raw_json)}B sha256={sha256_bytes(raw_json)}")
    print(f"  gz_path={out_path} gz_bytes={len(gz_bytes)}B sha256={sha256_bytes(gz_bytes)}")
    for reg in cap["registries"]:
        if reg["registry"] in ("minecraft:enchantment", "minecraft:worldgen/biome", "minecraft:dimension_type"):
            print(f"  {reg['registry']}: count={len(reg['entries'])} first3={reg['entries'][:3]} last1={reg['entries'][-1:]}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
