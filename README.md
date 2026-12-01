# Steam Profile Cloner

Native Windows desktop app (Rust + egui) that mirrors a Steam profile's
**display name** and **profile picture** onto the account currently signed in
to the Steam client — plus optional random name/picture mixing and a random
custom URL.

No password is entered. The app reads the Steam client's own CEF session
cookie, decrypts it with the Windows DPAPI key, and uses that session for the
Steam Community profile writes.

## Features

- **Clone a profile** from a `/profiles/<steamid64>` or `/id/<vanity>` URL, or
  a SteamID.
- **Name / Picture / Random URL** toggles — apply only what you select.
- **Randomize Selected** — generates only the checked fields. Name and picture
  can come from two different random profiles. Sources are large public Steam
  group member lists plus public app-review feeds, so it keeps working when
  group member lists are rate-limited. The random custom URL is checked
  against Steam and mutated if taken.
- **One active preview** — loading a target clears a pending random mix, and
  generating a mix clears the target. Apply always acts on the single visible
  preview: the target, or the random mix.
- **Past name** — random name from public Steam alias history
  (`/profiles/<id>/ajaxaliases/`), falling back to a random profile's history.
- **Random picture** — one random profile's avatar, previewed inline.
- Logs the exact source SteamID64 for the name and picture that were applied.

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
- Name and picture are selected by default; the random URL option is off by
  default.
- Avatars are normalised to 184×184 JPEG (small GIFs pass through).
- The app writes only temporary cookie copies and logs.

## Debug

```
target\debug\profile-clone.exe --check
target\debug\profile-clone.exe --check https://steamcommunity.com/id/someone
target\debug\profile-clone.exe --random-url
```

## Trademark

Steam and the Steam logo are trademarks of Valve Corporation. This project is
not affiliated with or endorsed by Valve.

## License

MIT — see [LICENSE](LICENSE).
