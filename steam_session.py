"""Steam session discovery for Profile Clone.

The Steam client keeps its web login in a Chromium (CEF) cookie database.
This module finds that database -- including installs virtualized by
Sandboxie -- decrypts the cookies with the Windows DPAPI key from the CEF
"Local State" file, and returns a requests.Session that is authenticated as
the account currently signed in to the Steam client.

No passwords or Steam Guard codes are involved.
"""
from __future__ import annotations

import base64
import ctypes
import json
import os
import re
import shutil
import sqlite3
import subprocess
import tempfile
import time
from ctypes import wintypes
from dataclasses import dataclass, field
from pathlib import Path
from urllib.parse import unquote

import requests
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

COMMUNITY = "https://steamcommunity.com"
USER_AGENT = (
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 "
    "(KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36"
)


class SessionError(RuntimeError):
    """Raised when the local Steam session cannot be used."""


@dataclass
class SessionInfo:
    steamid: str
    name: str
    avatar: str
    source: str
    sessionid: str
    http: requests.Session = field(repr=False)
    profile_url: str = ""

    @property
    def short_id(self) -> str:
        return self.steamid


# --------------------------------------------------------------------------- paths
def _safe_mtime(path: Path) -> float:
    try:
        return path.stat().st_mtime
    except OSError:
        return 0.0


def _steam_path() -> Path | None:
    try:
        import winreg

        with winreg.OpenKey(winreg.HKEY_CURRENT_USER, r"Software\Valve\Steam") as key:
            value, _ = winreg.QueryValueEx(key, "SteamPath")
            if value and Path(value).exists():
                return Path(value)
    except OSError:
        pass

    for raw in (
        r"C:\Program Files (x86)\Steam",
        r"C:\Program Files\Steam",
        r"D:\Steam",
        r"E:\Steam",
        r"C:\Steam",
        r"D:\Games\Steam",
    ):
        if Path(raw).exists():
            return Path(raw)
    return None


def _db_in(base: Path) -> Path | None:
    for rel in (
        "Default/Network/Cookies",
        "Network/Cookies",
        "Default/Cookies",
        "Cookies",
    ):
        candidate = base / rel
        if candidate.exists():
            return candidate
    return None


def _cef_candidates() -> list[tuple[Path, str]]:
    """Return (htmlcache dir, label) candidates, newest database first."""
    seen: set[str] = set()
    out: list[tuple[Path, str]] = []

    def add(path: Path, label: str) -> None:
        key = str(path).lower()
        if key in seen:
            return
        seen.add(key)
        out.append((path, label))

    local = Path(os.environ.get("LOCALAPPDATA", ""))
    add(local / "Steam" / "htmlcache", "Steam client")

    steam = _steam_path()
    if steam:
        add(steam / "config" / "htmlcache", "Steam client (legacy)")

    username = os.environ.get("USERNAME", "")
    sandbox_root = Path(r"C:\Sandbox")
    if sandbox_root.exists():
        roots: list[Path] = []
        user_root = sandbox_root / username if username else None
        if user_root and user_root.exists():
            roots.append(user_root)
        try:
            roots.extend(
                p for p in sandbox_root.iterdir()
                if p.is_dir() and (not user_root or p != user_root)
            )
        except OSError:
            pass

        for root in roots:
            try:
                boxes = [p for p in root.iterdir() if p.is_dir()]
            except OSError:
                continue
            boxes.sort(key=_safe_mtime, reverse=True)
            for box in boxes:
                label = f"Sandboxie: {box.name}"
                add(
                    box / "user" / "current" / "AppData" / "Local" / "Steam" / "htmlcache",
                    label,
                )
                if username:
                    add(
                        box / "drive" / "C" / "Users" / username / "AppData"
                        / "Local" / "Steam" / "htmlcache",
                        label,
                    )

    # Prefer the most recently written cookie database.
    def sort_key(item: tuple[Path, str]) -> float:
        db = _db_in(item[0])
        return _safe_mtime(db) if db else 0.0

    out.sort(key=sort_key, reverse=True)
    return out


# --------------------------------------------------------------------------- DPAPI
class _DATA_BLOB(ctypes.Structure):
    _fields_ = [
        ("cbData", wintypes.DWORD),
        ("pbData", ctypes.POINTER(ctypes.c_char)),
    ]


def _dpapi_unprotect(data: bytes) -> bytes:
    if not data:
        raise SessionError("Empty DPAPI blob")
    crypt32 = ctypes.windll.crypt32
    kernel32 = ctypes.windll.kernel32

    crypt32.CryptUnprotectData.argtypes = [
        ctypes.POINTER(_DATA_BLOB),
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        ctypes.c_void_p,
        wintypes.DWORD,
        ctypes.POINTER(_DATA_BLOB),
    ]
    crypt32.CryptUnprotectData.restype = wintypes.BOOL
    kernel32.LocalFree.argtypes = [ctypes.c_void_p]
    kernel32.LocalFree.restype = ctypes.c_void_p

    buffer = ctypes.create_string_buffer(data, len(data))
    blob_in = _DATA_BLOB(
        len(data), ctypes.cast(buffer, ctypes.POINTER(ctypes.c_char))
    )
    blob_out = _DATA_BLOB()

    # CRYPTPROTECT_UI_FORBIDDEN
    if not crypt32.CryptUnprotectData(
        ctypes.byref(blob_in), None, None, None, None, 0x1, ctypes.byref(blob_out)
    ):
        raise SessionError(
            f"Windows could not decrypt the Steam key (error {kernel32.GetLastError()})"
        )
    try:
        return ctypes.string_at(blob_out.pbData, blob_out.cbData)
    finally:
        kernel32.LocalFree(ctypes.cast(blob_out.pbData, ctypes.c_void_p))


def _master_key(local_state: Path) -> bytes:
    try:
        state = json.loads(local_state.read_text(encoding="utf-8"))
    except (OSError, ValueError) as exc:
        raise SessionError(f"Could not read Steam's Local State: {exc}") from exc

    encrypted_key = state.get("os_crypt", {}).get("encrypted_key")
    if not encrypted_key:
        raise SessionError("Steam's Local State has no os_crypt key")

    raw = base64.b64decode(encrypted_key)
    if raw[:5] != b"DPAPI":
        raise SessionError("Unexpected Steam key format")
    return _dpapi_unprotect(raw[5:])


def _decrypt_cookie(key: bytes, encrypted: bytes) -> str | None:
    if not encrypted:
        return None
    if encrypted[:3] in (b"v10", b"v11"):
        try:
            plain = AESGCM(key).decrypt(encrypted[3:15], encrypted[15:], None)
            return plain.decode("utf-8", "replace")
        except Exception:
            return None
    if encrypted[:3] == b"v20":
        # Chrome 127+ app-bound encryption. Steam's CEF does not use this.
        return None
    return encrypted.decode("utf-8", "replace")


# --------------------------------------------------------------------------- cookies
# ------------------------------------------------------------------- locked files
# The Steam client (and Sandboxie) open the cookie database with no sharing,
# so it cannot be copied while Steam runs. We locate the owning file handle
# inside steamwebhelper, duplicate it, and read the database through it.

_ntdll = ctypes.WinDLL("ntdll")
_k32 = ctypes.WinDLL("kernel32", use_last_error=True)

_k32.GetCurrentProcess.restype = wintypes.HANDLE
_k32.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
_k32.OpenProcess.restype = wintypes.HANDLE
_k32.DuplicateHandle.argtypes = [
    wintypes.HANDLE,
    wintypes.HANDLE,
    wintypes.HANDLE,
    ctypes.POINTER(wintypes.HANDLE),
    wintypes.DWORD,
    wintypes.BOOL,
    wintypes.DWORD,
]
_k32.DuplicateHandle.restype = wintypes.BOOL
_k32.CloseHandle.argtypes = [wintypes.HANDLE]
_k32.GetFileSizeEx.argtypes = [wintypes.HANDLE, ctypes.POINTER(ctypes.c_longlong)]
_k32.GetFileSizeEx.restype = wintypes.BOOL
_k32.GetFinalPathNameByHandleW.argtypes = [
    wintypes.HANDLE,
    wintypes.LPWSTR,
    wintypes.DWORD,
    wintypes.DWORD,
]
_k32.GetFinalPathNameByHandleW.restype = wintypes.DWORD


class _SYSTEM_HANDLE_ENTRY(ctypes.Structure):
    _fields_ = [
        ("Object", ctypes.c_void_p),
        ("UniqueProcessId", ctypes.c_size_t),
        ("HandleValue", ctypes.c_void_p),
        ("GrantedAccess", ctypes.c_ulong),
        ("CreatorBackTraceIndex", ctypes.c_ushort),
        ("ObjectTypeIndex", ctypes.c_ushort),
        ("HandleAttributes", ctypes.c_ulong),
        ("Reserved", ctypes.c_ulong),
    ]


class _IO_STATUS_BLOCK(ctypes.Structure):
    _fields_ = [
        ("Status", ctypes.c_long),
        ("Pad", ctypes.c_ulong),
        ("Information", ctypes.c_size_t),
    ]


class _UNICODE_STRING(ctypes.Structure):
    _fields_ = [
        ("Length", wintypes.USHORT),
        ("MaximumLength", wintypes.USHORT),
        ("Buffer", ctypes.c_void_p),
    ]


_ntdll.NtReadFile.argtypes = [
    wintypes.HANDLE,
    wintypes.HANDLE,
    ctypes.c_void_p,
    ctypes.c_void_p,
    ctypes.POINTER(_IO_STATUS_BLOCK),
    ctypes.c_void_p,
    wintypes.ULONG,
    ctypes.POINTER(ctypes.c_longlong),
    ctypes.c_void_p,
]
_ntdll.NtReadFile.restype = ctypes.c_long


def _webhelper_pids(network_only: bool = False) -> set[int]:
    if network_only:
        script = (
            "Get-CimInstance Win32_Process -Filter \"Name='steamwebhelper.exe'\" | "
            "Where-Object { $_.CommandLine -match 'network.mojom.NetworkService' } | "
            "Select-Object -ExpandProperty ProcessId"
        )
        try:
            output = subprocess.run(
                ["powershell", "-NoProfile", "-Command", script],
                capture_output=True,
                text=True,
                timeout=15,
                creationflags=0x08000000,
            ).stdout
            pids = {int(value) for value in output.split() if value.strip().isdigit()}
            if pids:
                return pids
        except Exception:
            pass

    try:
        output = subprocess.run(
            ["tasklist", "/FI", "IMAGENAME eq steamwebhelper.exe", "/FO", "CSV", "/NH"],
            capture_output=True,
            text=True,
            timeout=10,
            creationflags=0x08000000,
        ).stdout
    except Exception:
        return set()

    pids: set[int] = set()
    for line in output.splitlines():
        parts = [part.strip().strip('"') for part in line.split('","')]
        if len(parts) >= 2 and parts[0].strip('"').lower() == "steamwebhelper.exe":
            try:
                pids.add(int(parts[1]))
            except ValueError:
                continue
    return pids


def _system_handles(pids: set[int]) -> list[tuple[int, int, int, int]]:
    size = 1 << 20
    while True:
        buffer = ctypes.create_string_buffer(size)
        needed = ctypes.c_ulong(0)
        status = _ntdll.NtQuerySystemInformation(
            64, buffer, size, ctypes.byref(needed)
        )
        if status == 0:
            break
        if (status & 0xFFFFFFFF) == 0xC0000004:
            size = max(size * 2, needed.value + 65536)
            continue
        raise SessionError(f"Could not list process handles (status {status & 0xFFFFFFFF:#x})")

    count = ctypes.cast(buffer, ctypes.POINTER(ctypes.c_size_t)).contents.value
    entries = ctypes.cast(
        ctypes.addressof(buffer) + 16, ctypes.POINTER(_SYSTEM_HANDLE_ENTRY)
    )
    result: list[tuple[int, int, int, int]] = []
    for index in range(count):
        entry = entries[index]
        if entry.UniqueProcessId in pids:
            result.append(
                (
                    int(entry.UniqueProcessId),
                    int(entry.HandleValue or 0),
                    int(entry.ObjectTypeIndex),
                    int(entry.GrantedAccess),
                )
            )
    return result


def _file_type_index() -> int | None:
    import msvcrt

    handle, path = tempfile.mkstemp(prefix="profileclone_type_")
    os.close(handle)
    try:
        with open(path, "r+b") as file_object:
            target = msvcrt.get_osfhandle(file_object.fileno())
            for _pid, handle_value, type_index, _access in _system_handles({os.getpid()}):
                if handle_value == target:
                    return type_index
    finally:
        try:
            os.unlink(path)
        except OSError:
            pass
    return None


def _duplicate_handle(pid: int, handle_value: int, cache: dict[int, int]) -> int:
    process = cache.get(pid)
    if process is None:
        process = int(_k32.OpenProcess(0x0040 | 0x1000, False, pid) or 0)
        cache[pid] = process
    if not process:
        return 0

    duplicate = wintypes.HANDLE()
    if not _k32.DuplicateHandle(
        wintypes.HANDLE(process),
        wintypes.HANDLE(handle_value),
        _k32.GetCurrentProcess(),
        ctypes.byref(duplicate),
        0,
        False,
        0x2,
    ):
        return 0
    return int(duplicate.value or 0)


def _object_name(handle_value: int) -> str | None:
    buffer = ctypes.create_unicode_buffer(1024)
    length = _k32.GetFinalPathNameByHandleW(
        wintypes.HANDLE(handle_value), buffer, len(buffer), 0
    )
    if not length or length >= len(buffer):
        return None
    name = buffer.value
    if name.startswith("\\\\?\\"):
        name = name[4:]
    return name


def _path_tail(path: Path) -> str:
    text = str(path).lower().replace("/", "\\")
    if re.match(r"^[a-z]:\\", text):
        text = text[2:]
    return text


def _scan_for_cookie_handle(
    pids: set[int], file_type: int, tail: str
) -> tuple[int, str] | None:
    cache: dict[int, int] = {}
    best: tuple[int, str] | None = None

    try:
        for pid, handle_value, type_index, _access in _system_handles(pids):
            if type_index != file_type:
                continue
            duplicate = _duplicate_handle(pid, handle_value, cache)
            if not duplicate:
                continue
            name = _object_name(duplicate)
            if not name:
                _k32.CloseHandle(wintypes.HANDLE(duplicate))
                continue
            normalised = name.lower().replace("/", "\\")
            if not normalised.endswith("\\cookies"):
                _k32.CloseHandle(wintypes.HANDLE(duplicate))
                continue
            if tail and normalised.endswith(tail):
                if best:
                    _k32.CloseHandle(wintypes.HANDLE(best[0]))
                return duplicate, name
            if best is None:
                best = (duplicate, name)
            else:
                _k32.CloseHandle(wintypes.HANDLE(duplicate))
    finally:
        for process in cache.values():
            if process:
                _k32.CloseHandle(wintypes.HANDLE(process))

    return best


def _find_locked_handle(path: Path) -> tuple[int, str] | None:
    file_type = _file_type_index()
    if file_type is None:
        return None

    tail = _path_tail(path)
    network_pids = _webhelper_pids(network_only=True)
    if network_pids:
        found = _scan_for_cookie_handle(network_pids, file_type, tail)
        if found:
            return found

    all_pids = _webhelper_pids()
    if all_pids and not all_pids.issubset(network_pids):
        return _scan_for_cookie_handle(all_pids, file_type, tail)
    return None


def _read_handle_bytes(handle_value: int) -> bytes:
    data = bytearray()
    offset = 0
    chunk_size = 256 * 1024

    size = ctypes.c_longlong(0)
    if _k32.GetFileSizeEx(wintypes.HANDLE(handle_value), ctypes.byref(size)) and size.value:
        expected = size.value
    else:
        expected = 0

    while True:
        status_block = _IO_STATUS_BLOCK()
        buffer = ctypes.create_string_buffer(chunk_size)
        position = ctypes.c_longlong(offset)
        status = _ntdll.NtReadFile(
            wintypes.HANDLE(handle_value),
            None,
            None,
            None,
            ctypes.byref(status_block),
            buffer,
            chunk_size,
            ctypes.byref(position),
            None,
        )
        if status < 0:
            if (status & 0xFFFFFFFF) == 0xC0000011:  # STATUS_END_OF_FILE
                break
            raise SessionError(
                f"Could not read Steam's locked cookie database "
                f"(NTSTATUS {status & 0xFFFFFFFF:#x})"
            )
        count = int(status_block.Information)
        if not count:
            break
        data.extend(buffer.raw[:count])
        offset += count
        if expected and offset >= expected:
            break
        if offset > 32 * 1024 * 1024:
            break

    if not data:
        raise SessionError("Steam's cookie database could not be read")
    return bytes(data)


def _read_locked_file(path: Path) -> bytes:
    found = _find_locked_handle(path)
    if not found:
        raise SessionError(
            "Steam has its cookie database locked and its file handle "
            "could not be located. Retry, or connect manually."
        )
    handle_value, _name = found
    try:
        return _read_handle_bytes(handle_value)
    finally:
        _k32.CloseHandle(wintypes.HANDLE(handle_value))


def _copy_cookie_db(db: Path) -> tuple[Path, Path]:
    temp_dir = Path(tempfile.mkdtemp(prefix="profileclone_"))
    destination = temp_dir / "Cookies"

    try:
        shutil.copy2(db, destination)
    except OSError:
        destination.write_bytes(_read_locked_file(db))

    for name in ("Cookies-journal", "Cookies-wal", "Cookies-shm"):
        source = db.parent / name
        if not source.exists():
            continue
        try:
            shutil.copy2(source, temp_dir / name)
        except OSError:
            pass

    return destination, temp_dir


def _steam_cookie_rows(db: Path, local_state: Path) -> tuple[list[sqlite3.Row], bytes]:
    key = _master_key(local_state)
    copied, temp_dir = _copy_cookie_db(db)
    try:
        connection = sqlite3.connect(f"file:{copied}?mode=ro", uri=True)
        connection.row_factory = sqlite3.Row
        try:
            rows = connection.execute(
                "SELECT host_key, name, value, encrypted_value, path, "
                "is_secure, expires_utc FROM cookies "
                "WHERE host_key LIKE '%steam%'"
            ).fetchall()
        finally:
            connection.close()
        return rows, key
    finally:
        shutil.rmtree(temp_dir, ignore_errors=True)


def _is_expired(expires_utc: int) -> bool:
    if not expires_utc:
        return False
    return expires_utc / 1_000_000 - 11_644_473_600 < time.time()


def _pick_cookies(rows: list[sqlite3.Row], key: bytes) -> dict[str, str]:
    chosen: dict[str, tuple[float, str]] = {}
    for row in rows:
        host = (row["host_key"] or "").lower()
        if "steamcommunity.com" not in host:
            continue
        if _is_expired(row["expires_utc"] or 0):
            continue

        value = row["value"] or ""
        if not value:
            encrypted = row["encrypted_value"] or b""
            value = _decrypt_cookie(key, encrypted) or ""
        if not value:
            continue

        name = row["name"]
        score = float(row["expires_utc"] or 0)
        if (row["path"] or "") == "/":
            score += 1e18
        if host.startswith("."):
            score += 1e17
        if name not in chosen or score > chosen[name][0]:
            chosen[name] = (score, value)

    return {name: value for name, (_, value) in chosen.items()}


def _make_http(cookies: dict[str, str]) -> requests.Session:
    session = requests.Session()
    session.headers.update(
        {
            "User-Agent": USER_AGENT,
            "Accept-Language": "en-GB,en;q=0.9",
            "Accept": "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        }
    )
    for name, value in cookies.items():
        session.cookies.set(name, value, domain="steamcommunity.com", path="/")
    return session


def _steamid_from_cookie(value: str) -> str:
    decoded = unquote(value or "")
    match = re.match(r"^(\d{17})(?:\|\||$)", decoded)
    return match.group(1) if match else ""


def _validate(http: requests.Session) -> str:
    """Confirm the session can open the profile editor. Returns the SteamID64."""
    try:
        response = http.get(
            f"{COMMUNITY}/my/edit/info", timeout=25, allow_redirects=True
        )
    except requests.RequestException as exc:
        raise SessionError(f"Could not reach Steam Community: {exc}") from exc

    if "login.steampowered.com" in response.url or "/login/" in response.url:
        raise SessionError("Steam says this session is signed out")
    if response.status_code == 429:
        raise SessionError("Steam is rate-limiting requests; wait a minute")
    if response.status_code != 200:
        raise SessionError(f"Steam returned HTTP {response.status_code}")
    if "profile_edit_config" not in response.text:
        raise SessionError("Steam did not return the profile editor")

    match = re.search(r"/profiles/(\d{17})", response.url)
    steamid = match.group(1) if match else ""

    if not steamid:
        for cookie in http.cookies:
            if cookie.name == "steamLoginSecure":
                steamid = _steamid_from_cookie(cookie.value)
                if steamid:
                    break
    if not steamid:
        raise SessionError("Could not determine which account is signed in")
    return steamid


def _summary(http: requests.Session, steamid: str) -> tuple[str, str]:
    try:
        response = http.get(
            f"{COMMUNITY}/profiles/{steamid}/?xml=1&l=english", timeout=25
        )
    except requests.RequestException as exc:
        raise SessionError(f"Could not load the profile summary: {exc}") from exc

    if response.status_code == 429:
        raise SessionError("Steam is rate-limiting requests; wait a minute")
    try:
        import xml.etree.ElementTree as ET

        root = ET.fromstring(response.content)
    except Exception as exc:
        raise SessionError("Steam returned an unreadable profile summary") from exc

    name = (root.findtext("steamID") or "").strip()
    avatar = (root.findtext("avatarFull") or root.findtext("avatarMedium") or "").strip()
    if not name:
        raise SessionError("Could not read your Steam name")
    return name, avatar


def _finish_session(
    http: requests.Session, source: str, steamid: str
) -> SessionInfo:
    sessionid = http.cookies.get("sessionid", domain="steamcommunity.com") or ""
    if not sessionid:
        sessionid = http.cookies.get("sessionid") or ""
    if not sessionid:
        import secrets

        sessionid = secrets.token_hex(12)
        http.cookies.set("sessionid", sessionid, domain="steamcommunity.com", path="/")

    name, avatar = _summary(http, steamid)
    return SessionInfo(
        steamid=steamid,
        name=name,
        avatar=avatar,
        source=source,
        sessionid=sessionid,
        http=http,
        profile_url=f"{COMMUNITY}/profiles/{steamid}",
    )


def _discover_from_candidate(base: Path, label: str) -> SessionInfo:
    db = _db_in(base)
    if not db:
        raise SessionError("no cookie database")
    local_state = base / "Local State"
    if not local_state.exists():
        raise SessionError("no Local State key file")

    rows, key = _steam_cookie_rows(db, local_state)
    cookies = _pick_cookies(rows, key)
    if not cookies.get("steamLoginSecure"):
        raise SessionError("no Steam login cookie (client not signed in?)")

    http = _make_http(cookies)
    steamid = _validate(http)
    claimed = _steamid_from_cookie(cookies["steamLoginSecure"])
    if claimed and claimed != steamid:
        steamid = claimed
    return _finish_session(http, label, steamid)


def discover_session() -> SessionInfo:
    """Find and validate the Steam client's current web session."""
    candidates = _cef_candidates()
    if not candidates:
        raise SessionError("Steam does not appear to be installed")

    errors: list[str] = []
    for base, label in candidates[:6]:
        if not _db_in(base):
            continue
        try:
            return _discover_from_candidate(base, label)
        except SessionError as exc:
            errors.append(f"{label}: {exc}")
        except Exception as exc:  # defensive: keep trying other stores
            errors.append(f"{label}: {type(exc).__name__}: {exc}")

    detail = "\n".join(f"- {line}" for line in errors) or "- no usable cookie store found"
    raise SessionError(
        "Could not use the Steam client's session. Make sure Steam is open and "
        "signed in, then retry.\n" + detail
    )


def session_from_cookie_string(text: str) -> SessionInfo:
    """Build a session from a pasted steamLoginSecure cookie (fallback path)."""
    text = (text or "").strip()
    if not text:
        raise SessionError("No cookie value was pasted")

    cookies: dict[str, str] = {}
    if "steamLoginSecure" in text:
        for part in text.replace("\n", ";").split(";"):
            if "=" not in part:
                continue
            name, value = part.split("=", 1)
            cookies[name.strip()] = value.strip()
        value = cookies.get("steamLoginSecure", "")
    else:
        value = text

    value = value.strip().strip('"').strip("'")
    cookies["steamLoginSecure"] = value
    if not _steamid_from_cookie(value):
        raise SessionError("That does not look like a steamLoginSecure value")

    http = _make_http(cookies)
    steamid = _validate(http)
    return _finish_session(http, "manual cookie", steamid)
