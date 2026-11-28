# Profile Clone

A small Windows desktop app that copies a Steam profile's **display name** and
**profile picture** onto the account currently signed in to the Steam client.

No password is typed into the app. It reads the Steam client's own Chromium
session cookie from disk, decrypts it with your Windows user key (DPAPI), and
uses that session just like the Steam client's built-in browser does.

## Run

Double-click `ProfileClone.exe` (or `run.bat`).

The window shows your account on the left. Paste a profile URL such as

```
https://steamcommunity.com/id/someone
https://steamcommunity.com/profiles/<steamid64>
```

press **FETCH**, then **CLONE PROFILE**. Tick or untick name/picture as needed.
Every clone saves your previous name and picture, so **Restore last profile**
puts them back.

## Requirements

- Windows, Steam installed and signed in.
- The Steam client can be running normally or inside **Sandboxie**; both cookie
  stores are detected automatically.
- Internet access to steamcommunity.com.

## How the session is found

1. `%LOCALAPPDATA%\Steam\htmlcache` (normal Steam client).
2. `<Steam>\config\htmlcache` (older clients).
3. `C:\Sandbox\<user>\<box>\user\current\AppData\Local\Steam\htmlcache` and the
   `drive\C\...` layout (Sandboxie).

The Steam client keeps the cookie database open with no sharing, so the app
finds the owning file handle inside the CEF **network service** process,
duplicates it, and reads the database through that handle. It then decrypts the
`os_crypt` key with DPAPI and the `v10`/`v11` AES-GCM cookie values, and loads
`steamLoginSecure` + `sessionid` into a requests session.

If the session cannot be read (Steam closed, locked DB, signed out), use
**Paste cookies**: open steamcommunity.com in a browser, F12 → Application →
Cookies, copy `steamLoginSecure` (and `sessionid`), paste it in.

## Verified

- Session discovery against a live, Sandboxie-hosted Steam client.
- Target profile fetch (name + avatar).
- No-op write test: name re-saved and current avatar re-uploaded, both accepted
  by Steam (uploaded asset returned HTTP 200).

## Notes

- Steam rate-limits name changes if you do them too often; the app shows the
  server's message.
- Avatars are normalised to a 184×184 JPEG (animated GIFs under 1 MB are kept
  as GIF).
- Copying a name that Steam's profanity filter rejects will fail with Steam's
  own error message.
- `data/backup.json` and `data/backup_avatar.bin` hold the last profile so you
  can restore it.

## Debug

```
run-console.bat --check
run-console.bat --check https://steamcommunity.com/id/someone
```

`--check` prints the detected session and fetches the target profile without
changing anything. `selftest.py` performs the no-op write test.
