//! Discover and decrypt the Steam client's own CEF web session.
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use rand::RngCore;
use reqwest::blocking::Client;
use reqwest::cookie::Jar;

use crate::win;

pub const COMMUNITY: &str = "https://steamcommunity.com";
const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                  (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36";

#[derive(Clone)]
pub struct Session {
    pub steamid: String,
    pub name: String,
    pub avatar: String,
    pub source: String,
    pub sessionid: String,
    pub client: Client,
}

fn find_db(base: &Path) -> Option<PathBuf> {
    [
        "Default/Network/Cookies",
        "Network/Cookies",
        "Default/Cookies",
        "Cookies",
    ]
    .iter()
    .map(|rel| base.join(rel))
    .find(|path| path.exists())
}

fn candidates() -> Vec<(PathBuf, String)> {
    let mut out: Vec<(PathBuf, String)> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let mut add = |path: PathBuf, label: &str| {
        let key = path.to_string_lossy().to_lowercase();
        if seen.insert(key) {
            out.push((path, label.to_string()));
        }
    };

    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        add(
            PathBuf::from(local).join("Steam").join("htmlcache"),
            "Steam client",
        );
    }
    if let Some(steam) = win::steam_path() {
        add(
            steam.join("config").join("htmlcache"),
            "Steam client (legacy)",
        );
    }

    let username = std::env::var("USERNAME").unwrap_or_default();
    let sandbox = PathBuf::from(r"C:\Sandbox");
    if sandbox.exists() {
        let mut roots: Vec<PathBuf> = Vec::new();
        if !username.is_empty() {
            let user_root = sandbox.join(&username);
            if user_root.exists() {
                roots.push(user_root);
            }
        }
        if let Ok(entries) = fs::read_dir(&sandbox) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() && !roots.contains(&path) {
                    roots.push(path);
                }
            }
        }
        for root in roots {
            let mut boxes: Vec<PathBuf> = fs::read_dir(&root)
                .map(|entries| {
                    entries
                        .flatten()
                        .map(|entry| entry.path())
                        .filter(|path| path.is_dir())
                        .collect()
                })
                .unwrap_or_default();
            boxes.sort_by_key(|path| {
                fs::metadata(path)
                    .and_then(|meta| meta.modified())
                    .unwrap_or(UNIX_EPOCH)
            });
            boxes.reverse();
            for boxed in boxes {
                let label = format!("Sandboxie: {}", boxed.file_name().unwrap_or_default().to_string_lossy());
                add(
                    boxed
                        .join("user")
                        .join("current")
                        .join("AppData")
                        .join("Local")
                        .join("Steam")
                        .join("htmlcache"),
                    &label,
                );
                if !username.is_empty() {
                    add(
                        boxed
                            .join("drive")
                            .join("C")
                            .join("Users")
                            .join(&username)
                            .join("AppData")
                            .join("Local")
                            .join("Steam")
                            .join("htmlcache"),
                        &label,
                    );
                }
            }
        }
    }

    out.sort_by_key(|(base, _)| {
        find_db(base)
            .and_then(|db| fs::metadata(db).and_then(|meta| meta.modified()).ok())
            .unwrap_or(UNIX_EPOCH)
    });
    out.reverse();
    out
}

fn master_key(local_state: &Path) -> Result<Vec<u8>> {
    let text = fs::read_to_string(local_state)
        .with_context(|| format!("reading {}", local_state.display()))?;
    let value: serde_json::Value = serde_json::from_str(&text)?;
    let encoded = value
        .get("os_crypt")
        .and_then(|crypt| crypt.get("encrypted_key"))
        .and_then(|key| key.as_str())
        .ok_or_else(|| anyhow!("Steam's Local State has no os_crypt key"))?;
    let raw = base64::engine::general_purpose::STANDARD.decode(encoded)?;
    if raw.len() < 6 || &raw[..5] != b"DPAPI" {
        bail!("unexpected Steam key format");
    }
    win::dpapi_unprotect(&raw[5..])
}

fn decrypt_cookie(key: &[u8], encrypted: &[u8]) -> Option<String> {
    if encrypted.is_empty() {
        return None;
    }
    if encrypted.len() > 15 && (encrypted[..3].starts_with(b"v10") || encrypted[..3].starts_with(b"v11")) {
        let nonce = Nonce::from_slice(&encrypted[3..15]);
        let cipher = Aes256Gcm::new_from_slice(key).ok()?;
        let plain = cipher.decrypt(nonce, &encrypted[15..]).ok()?;
        return Some(String::from_utf8_lossy(&plain).to_string());
    }
    if encrypted.starts_with(b"v20") {
        return None;
    }
    Some(String::from_utf8_lossy(encrypted).to_string())
}

fn expired(expires_utc: i64) -> bool {
    if expires_utc == 0 {
        return false;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    expires_utc / 1_000_000 - 11_644_473_600 < now
}

fn read_locked_with_timeout(path: &Path) -> Result<Vec<u8>> {
    let path = path.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(win::read_locked_file(&path));
    });
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(result) => result,
        Err(_) => bail!("timed out reading Steam's locked cookie database"),
    }
}

fn read_cookie_db(db: &Path, local_state: &Path) -> Result<HashMap<String, String>> {
    let key = master_key(local_state)?;
    let temp = std::env::temp_dir().join(format!("profileclone-{}", std::process::id()));
    fs::create_dir_all(&temp)?;
    let copy = temp.join("Cookies");

    if fs::copy(db, &copy).is_err() {
        let bytes = read_locked_with_timeout(db)?;
        fs::write(&copy, bytes)?;
    }

    let connection = rusqlite::Connection::open_with_flags(
        &copy,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let mut statement = connection.prepare(
        "SELECT host_key, name, value, encrypted_value, path, expires_utc \
         FROM cookies WHERE host_key LIKE '%steam%'",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, Vec<u8>>(3)?,
            row.get::<_, String>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;

    let mut chosen: HashMap<String, (i64, String)> = HashMap::new();
    for row in rows {
        let (host, name, value, encrypted, path, expires) = row?;
        let host = host.to_lowercase();
        if !host.contains("steamcommunity.com") || expired(expires) {
            continue;
        }
        let value = if value.is_empty() {
            decrypt_cookie(&key, &encrypted).unwrap_or_default()
        } else {
            value
        };
        if value.is_empty() {
            continue;
        }
        let mut score = expires;
        if path == "/" {
            score += 1_000_000_000_000_000_000;
        }
        if host.starts_with('.') {
            score += 100_000_000_000_000_000;
        }
        if chosen.get(&name).map(|(best, _)| score > *best).unwrap_or(true) {
            chosen.insert(name, (score, value));
        }
    }

    let _ = fs::remove_dir_all(&temp);
    Ok(chosen
        .into_iter()
        .map(|(name, (_, value))| (name, value))
        .collect())
}

fn make_client(cookies: &HashMap<String, String>) -> Result<Client> {
    let jar = Arc::new(Jar::default());
    let url = COMMUNITY.parse()?;
    for (name, value) in cookies {
        jar.add_cookie_str(
            &format!("{name}={value}; Domain=steamcommunity.com; Path=/"),
            &url,
        );
    }
    Ok(Client::builder()
        .cookie_provider(jar)
        .user_agent(UA)
        .timeout(Duration::from_secs(15))
        .build()?)
}

fn steamid_from_cookie(value: &str) -> String {
    let decoded = percent_encoding::percent_decode_str(value)
        .decode_utf8_lossy()
        .to_string();
    decoded
        .split("||")
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

fn validate(client: &Client, claimed: &str) -> Result<String> {
    let response = client
        .get(format!("{COMMUNITY}/my/edit/info"))
        .send()
        .context("reaching Steam Community")?;
    let final_url = response.url().to_string();
    if final_url.contains("login") {
        bail!("Steam says this session is signed out");
    }
    if !response.status().is_success() {
        bail!("Steam returned HTTP {}", response.status());
    }
    let body = response.text()?;
    if !body.contains("profile_edit_config") {
        bail!("Steam did not return the profile editor");
    }
    if !claimed.is_empty() {
        return Ok(claimed.to_string());
    }
    let re = regex::Regex::new(r"/profiles/(\d{17})")?;
    re.captures(&final_url)
        .map(|caps| caps[1].to_string())
        .ok_or_else(|| anyhow!("could not determine the signed-in account"))
}

fn summary(client: &Client, steamid: &str) -> Result<(String, String)> {
    let response = client
        .get(format!("{COMMUNITY}/profiles/{steamid}/?xml=1&l=english"))
        .send()
        .context("loading the profile summary")?;
    if !response.status().is_success() {
        bail!("Steam returned HTTP {}", response.status());
    }
    let text = response.text()?;
    let doc = roxmltree::Document::parse(&text).context("parsing the profile XML")?;
    let name = doc
        .descendants()
        .find(|node| node.has_tag_name("steamID"))
        .and_then(|node| node.text())
        .unwrap_or("")
        .trim()
        .to_string();
    let avatar = doc
        .descendants()
        .find(|node| node.has_tag_name("avatarFull"))
        .and_then(|node| node.text())
        .or_else(|| {
            doc.descendants()
                .find(|node| node.has_tag_name("avatarMedium"))
                .and_then(|node| node.text())
        })
        .unwrap_or("")
        .trim()
        .to_string();
    if name.is_empty() {
        bail!("could not read the account name");
    }
    Ok((name, avatar))
}

fn finish(client: Client, source: &str, steamid: String, sessionid: String) -> Result<Session> {
    let (name, avatar) = summary(&client, &steamid)?;
    Ok(Session {
        steamid,
        name,
        avatar,
        source: source.to_string(),
        sessionid,
        client,
    })
}

fn try_candidate(base: &Path, label: &str) -> Result<Session> {
    let db = find_db(base).ok_or_else(|| anyhow!("no cookie database"))?;
    let local_state = base.join("Local State");
    if !local_state.exists() {
        bail!("no Local State key file");
    }
    let cookies = read_cookie_db(&db, &local_state)?;
    let login = cookies
        .get("steamLoginSecure")
        .ok_or_else(|| anyhow!("no Steam login cookie (client signed out?)"))?;
    let claimed = steamid_from_cookie(login);
    let client = make_client(&cookies)?;
    let steamid = validate(&client, &claimed)?;
    let sessionid = cookies.get("sessionid").cloned().unwrap_or_else(|| {
        let mut bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    });
    finish(client, label, steamid, sessionid)
}

pub fn discover_session() -> Result<Session> {
    let mut errors = Vec::new();
    for (base, label) in candidates() {
        if find_db(&base).is_none() {
            continue;
        }
        match try_candidate(&base, &label) {
            Ok(session) => return Ok(session),
            Err(error) => errors.push(format!("{label}: {error}")),
        }
    }
    let detail = if errors.is_empty() {
        "- no usable cookie store found".to_string()
    } else {
        errors
            .iter()
            .map(|line| format!("- {line}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    bail!("Could not use the Steam client's session. Make sure Steam is open and signed in.\n{detail}")
}

pub fn session_from_cookie(text: &str) -> Result<Session> {
    let text = text.trim();
    if text.is_empty() {
        bail!("no cookie value was pasted");
    }
    let mut cookies = HashMap::new();
    if text.contains("steamLoginSecure") {
        for part in text.replace('\n', ";").split(';') {
            if let Some((name, value)) = part.split_once('=') {
                cookies.insert(name.trim().to_string(), value.trim().to_string());
            }
        }
    } else {
        cookies.insert("steamLoginSecure".to_string(), text.to_string());
    }
    let login = cookies
        .get("steamLoginSecure")
        .cloned()
        .unwrap_or_default()
        .trim_matches('"')
        .to_string();
    let claimed = steamid_from_cookie(&login);
    if claimed.len() != 17 {
        bail!("that does not look like a steamLoginSecure value");
    }
    cookies.insert("steamLoginSecure".to_string(), login);
    let client = make_client(&cookies)?;
    let steamid = validate(&client, &claimed)?;
    let sessionid = cookies.get("sessionid").cloned().unwrap_or_else(|| {
        let mut bytes = [0u8; 12];
        rand::thread_rng().fill_bytes(&mut bytes);
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    });
    finish(client, "manual cookie", steamid, sessionid)
}
