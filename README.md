# Steam Profile Cloner

Native Windows desktop app (Rust + egui) that mirrors a Steam profile's
**display name** and **profile picture** onto the account currently signed in
to the Steam client — plus optional random name/picture mixing and a random
custom URL.

No password is entered. The app reads the Steam client's own CEF session
cookie, decrypts it with the Windows DPAPI key, and uses that session for the
Steam Community profile writes.

## Features

- **Clone profile** — tick Name, Picture and/or URL; fetches the target from a
  `/profiles/<steamid64>` or `/id/<vanity>` URL and applies the selected fields.
- **Random mix** — name from one random real profile and picture from a
  **different** random profile, previewed inline on the main window with
  `Apply both` / `Reroll` / `Cancel`.
- **Past name** — random name from public Steam alias history
  (`/profiles/<id>/ajaxaliases/`), falling back to a random profile's history.
- **Random picture** — one random profile's avatar, previewed inline.
- **URL (random)** — optional, **off by default**. Generates a 12-character
  alphanumeric custom URL, checks `/id/<candidate>/`, and changes three
  characters if the name is taken before trying again.
- Logs name/picture sources as `name taken from (7656119...)` and
  `picture taken from (7656119...)`.

## Session discovery

1. `%LOCALAPPDATA%\Steam\htmlcache`
2. `<Steam>\config\htmlcache`
3. Sandboxie boxes under `C:\Sandbox\<user>\<box>\...`

The Steam client keeps `Cookies` open with no sharing. The app locates the
owning handle in the CEF **network service** process, duplicates it, reads the
SQLite database with `NtReadFile`, then decrypts `v10`/`v11` cookies with
DPAPI + AES-256-GCM. If that fails, paste a `steamLoginSecure` cookie from a
browser via **Paste cookie**.

## Build

```
cargo build --release
```

The exe is `target\release\profile-clone.exe`. `build.bat` copies it to
`SteamProfileCloner.exe`; `run.bat` launches the built exe.

## Notes

- Steam rate-limits name/URL changes; the app surfaces the server message.
- The URL checkbox is deliberately off by default; name and picture are on.
- Avatars are normalised to 184×184 JPEG (GIFs under 1 MB pass through).
- Nothing is written to disk except temporary cookie copies and logs.

## Debug

```
target\debug\profile-clone.exe --check
target\debug\profile-clone.exe --check https://steamcommunity.com/id/someone
target\debug\profile-clone.exe --random-url
```
