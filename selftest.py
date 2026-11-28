"""No-op write test: re-save the current name and re-upload the current avatar."""
from steam_api import (
    download_image,
    fetch_profile,
    prepare_avatar,
    set_avatar,
    set_persona_name,
)
from steam_session import discover_session

session = discover_session()
print(f"SESSION  {session.steamid}  {session.name}  [{session.source}]")
profile = fetch_profile(session.http, session.steamid)
print(f"PROFILE  {profile.name}  {profile.avatar}")

name = set_persona_name(session.http, session.steamid, session.sessionid, profile.name)
print(f"NAME OK  {name}")

raw = download_image(session.http, profile.avatar)
data, filename, content_type = prepare_avatar(raw)
print(f"AVATAR   {len(raw)} bytes downloaded -> {len(data)} bytes {content_type}")
url = set_avatar(
    session.http, session.steamid, session.sessionid, data, filename, content_type
)
print(f"AVATAR OK  {url}")

again = fetch_profile(session.http, session.steamid)
print(f"VERIFY   {again.name}  {again.avatar}")
