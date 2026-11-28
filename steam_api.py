"""Steam Community profile operations used by Profile Clone.

Reads public profile summaries (name + avatar) and performs the two
authenticated writes: persona name and avatar upload.
"""
from __future__ import annotations

import html as html_module
import io
import json
import re
from dataclasses import dataclass
from urllib.parse import quote, urlparse
from xml.etree import ElementTree as ET

import requests
from PIL import Image

COMMUNITY = "https://steamcommunity.com"
MAX_IMAGE_BYTES = 8 * 1024 * 1024


class SteamAPIError(RuntimeError):
    """Raised when Steam rejects or fails a profile operation."""


@dataclass
class Profile:
    steamid: str
    name: str
    avatar: str
    url: str

    @property
    def short_url(self) -> str:
        return self.url.replace("https://", "").replace("http://", "")


def is_steamid64(value: str) -> bool:
    return bool(re.fullmatch(r"7656119\d{10}", (value or "").strip()))


def parse_profile_input(text: str) -> tuple[str | None, str | None]:
    """Return (steamid64, vanity). Exactly one is set."""
    text = (text or "").strip()
    if not text:
        raise SteamAPIError("Paste a Steam profile URL first.")

    if is_steamid64(text):
        return text, None

    if "steamcommunity.com" not in text.lower():
        if "/" in text or "." in text:
            raise SteamAPIError(
                "That does not look like a Steam Community profile URL."
            )
        # Allow a bare custom URL, e.g. "gaben".
        return None, text.strip("/")

    if not text.lower().startswith(("http://", "https://")):
        text = "https://" + text

    parsed = urlparse(text)
    if "steamcommunity.com" not in parsed.netloc.lower():
        raise SteamAPIError("Only steamcommunity.com profile URLs are supported.")

    parts = [part for part in parsed.path.split("/") if part]
    if not parts:
        raise SteamAPIError("That URL does not point at a profile.")

    if parts[0] == "profiles":
        if len(parts) < 2 or not is_steamid64(parts[1]):
            raise SteamAPIError("The SteamID64 in that URL looks invalid.")
        return parts[1], None

    if parts[0] == "id":
        if len(parts) < 2:
            raise SteamAPIError("That custom URL is missing its name.")
        return None, parts[1]

    if parts[0] == "my":
        return "my", None

    raise SteamAPIError(
        "Use a /profiles/<steamid64> or /id/<custom-name> profile URL."
    )


def _get_xml(http: requests.Session, url: str) -> ET.Element:
    try:
        response = http.get(url, timeout=25)
    except requests.RequestException as exc:
        raise SteamAPIError(f"Could not reach Steam Community: {exc}") from exc

    if response.status_code == 404:
        raise SteamAPIError("That profile does not exist.")
    if response.status_code == 429:
        raise SteamAPIError("Steam is rate-limiting requests. Wait a minute and retry.")
    if response.status_code != 200:
        raise SteamAPIError(f"Steam returned HTTP {response.status_code}.")

    try:
        return ET.fromstring(response.content)
    except ET.ParseError as exc:
        raise SteamAPIError("Steam returned an unreadable profile page.") from exc


def resolve_vanity(http: requests.Session, vanity: str) -> str:
    root = _get_xml(http, f"{COMMUNITY}/id/{quote(vanity)}/?xml=1&l=english")
    steamid = (root.findtext("steamID64") or "").strip()
    if not is_steamid64(steamid):
        error = (root.findtext("error") or "Could not resolve that custom URL.").strip()
        raise SteamAPIError(error)
    return steamid


def resolve_my(http: requests.Session) -> str:
    try:
        response = http.get(f"{COMMUNITY}/my/", timeout=25, allow_redirects=True)
    except requests.RequestException as exc:
        raise SteamAPIError(f"Could not resolve your profile: {exc}") from exc

    match = re.search(r"/profiles/(\d{17})", response.url)
    if match:
        return match.group(1)
    match = re.search(r"/id/([^/?#]+)", response.url)
    if match:
        return resolve_vanity(http, match.group(1))
    raise SteamAPIError("Could not work out your own profile URL.")


def fetch_profile(http: requests.Session, text: str) -> Profile:
    steamid, vanity = parse_profile_input(text)
    if steamid == "my":
        steamid = resolve_my(http)
    elif vanity:
        steamid = resolve_vanity(http, vanity)

    root = _get_xml(http, f"{COMMUNITY}/profiles/{steamid}/?xml=1&l=english")
    name = (root.findtext("steamID") or "").strip()
    avatar = (
        root.findtext("avatarFull")
        or root.findtext("avatarMedium")
        or root.findtext("avatar")
        or ""
    ).strip()

    if not name:
        error = (root.findtext("error") or "").strip()
        raise SteamAPIError(error or "Could not read that profile's name.")

    return Profile(
        steamid=steamid,
        name=name,
        avatar=avatar,
        url=f"{COMMUNITY}/profiles/{steamid}",
    )


def download_image(http: requests.Session, url: str) -> bytes:
    if not url:
        raise SteamAPIError("That profile has no avatar to copy.")
    try:
        response = http.get(url, timeout=30)
    except requests.RequestException as exc:
        raise SteamAPIError(f"Could not download the avatar: {exc}") from exc
    if response.status_code != 200:
        raise SteamAPIError(f"Could not download the avatar (HTTP {response.status_code}).")
    if len(response.content) > MAX_IMAGE_BYTES:
        raise SteamAPIError("That avatar image is too large.")
    return response.content


def prepare_avatar(raw: bytes) -> tuple[bytes, str, str]:
    """Normalise an avatar to something Steam accepts. Returns (data, name, mime)."""
    try:
        image = Image.open(io.BytesIO(raw))
        image.load()
    except Exception as exc:
        raise SteamAPIError("The profile picture is not a readable image.") from exc

    if (image.format or "").upper() == "GIF" and len(raw) <= 1_000_000:
        return raw, "avatar.gif", "image/gif"

    image = image.convert("RGB")
    width, height = image.size
    side = min(width, height)
    left = (width - side) // 2
    top = (height - side) // 2
    image = image.crop((left, top, left + side, top + side))
    if side > 184:
        image = image.resize((184, 184), Image.LANCZOS)

    output = io.BytesIO()
    image.save(output, "JPEG", quality=92, optimize=True)
    data = output.getvalue()
    if len(data) > 1_000_000:
        output = io.BytesIO()
        image.save(output, "JPEG", quality=80, optimize=True)
        data = output.getvalue()
    return data, "avatar.jpg", "image/jpeg"


def _edit_config(page: str) -> dict:
    candidates = [
        r'id="profile_edit_config"[^>]*data-profile-edit="([^"]*)"',
        r'data-profile-edit="([^"]*)"[^>]*id="profile_edit_config"',
        r'data-profile-edit="([^"]*)"',
    ]
    raw = None
    for pattern in candidates:
        match = re.search(pattern, page)
        if match:
            raw = match.group(1)
            break
    if not raw:
        raise SteamAPIError(
            "Steam did not return your profile settings. Sign in to Steam again."
        )
    try:
        return json.loads(html_module.unescape(raw))
    except ValueError as exc:
        raise SteamAPIError("Steam returned unreadable profile settings.") from exc


def set_persona_name(
    http: requests.Session, steamid: str, sessionid: str, new_name: str
) -> str:
    try:
        response = http.get(
            f"{COMMUNITY}/profiles/{steamid}/edit/info", timeout=30
        )
    except requests.RequestException as exc:
        raise SteamAPIError(f"Could not open the profile editor: {exc}") from exc

    if response.status_code != 200:
        raise SteamAPIError(
            f"Could not open the profile editor (HTTP {response.status_code})."
        )
    if "login" in response.url and "steamcommunity.com" not in response.url:
        raise SteamAPIError("Steam signed you out. Reconnect your session.")

    config = _edit_config(response.text)
    location = config.get("LocationData") or {}
    links = config.get("rgWebLinks") or config.get("WebLinks") or []

    values = {
        "sessionID": sessionid,
        "type": "profileSave",
        "personaName": new_name,
        "real_name": config.get("strRealName", "") or "",
        "summary": config.get("strSummary", "") or "",
        "country": location.get("locCountryCode", "") or "",
        "state": location.get("locStateCode", "") or "",
        "city": location.get("locCityCode", "") or "",
        "customURL": config.get("strCustomURL", "") or "",
        "json": "1",
    }
    for index in range(3):
        link = links[index] if index < len(links) else {}
        values[f"weblink_{index + 1}_title"] = link.get("strTitle", "") or ""
        values[f"weblink_{index + 1}_url"] = link.get("strURL", "") or ""

    try:
        response = http.post(
            f"{COMMUNITY}/profiles/{steamid}/edit",
            data=values,
            timeout=30,
            headers={"Referer": f"{COMMUNITY}/profiles/{steamid}/edit/info"},
        )
    except requests.RequestException as exc:
        raise SteamAPIError(f"Could not save the name: {exc}") from exc

    if response.status_code == 429:
        raise SteamAPIError("Steam is rate-limiting name changes. Wait a bit.")
    try:
        result = response.json()
    except ValueError as exc:
        raise SteamAPIError(
            "Steam returned an unexpected response while saving the name."
        ) from exc

    if not result.get("success"):
        message = result.get("message") or "Steam rejected the name change."
        raise SteamAPIError(message)
    return result.get("personaName") or new_name


def set_avatar(
    http: requests.Session,
    steamid: str,
    sessionid: str,
    data: bytes,
    filename: str,
    content_type: str,
) -> str:
    form = {
        "MAX_FILE_SIZE": str(len(data)),
        "type": "player_avatar_image",
        "sId": steamid,
        "sessionid": sessionid,
        "doSub": "1",
        "json": "1",
    }
    files = {"avatar": (filename, data, content_type)}

    try:
        response = http.post(
            f"{COMMUNITY}/actions/FileUploader",
            data=form,
            files=files,
            timeout=60,
            headers={"Referer": f"{COMMUNITY}/profiles/{steamid}/edit"},
        )
    except requests.RequestException as exc:
        raise SteamAPIError(f"Could not upload the avatar: {exc}") from exc

    if response.status_code == 429:
        raise SteamAPIError("Steam is rate-limiting avatar uploads. Wait a bit.")
    try:
        result = response.json()
    except ValueError as exc:
        raise SteamAPIError("Steam returned an unexpected avatar response.") from exc

    if not result.get("success"):
        message = result.get("message") or "Steam rejected the avatar."
        raise SteamAPIError(message)
    return (result.get("images") or {}).get("full", "")
