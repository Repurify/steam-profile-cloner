//! Steam Community profile reads and writes.
use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use rand::seq::SliceRandom;
use rand::Rng;
use regex::Regex;
use reqwest::blocking::multipart::{Form, Part};
use reqwest::blocking::Client;
use serde_json::Value;
use url::Url;

use crate::session::COMMUNITY;

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct Profile {
    pub steamid: String,
    pub name: String,
    pub avatar: String,
}

impl Profile {
    pub fn source_label(&self) -> String {
        format!("\"{}\" ({})", self.name, self.steamid)
    }
}

#[derive(Clone, Debug)]
pub struct Alias {
    pub name: String,
    pub changed: String,
}

pub fn is_steamid64(value: &str) -> bool {
    value.len() == 17
        && value.starts_with("7656119")
        && value.chars().all(|c| c.is_ascii_digit())
}

enum Parsed {
    SteamId(String),
    Vanity(String),
    My,
}

fn parse_input(input: &str) -> Result<Parsed> {
    let text = input.trim();
    if text.is_empty() {
        bail!("Paste a Steam profile URL first.");
    }
    if is_steamid64(text) {
        return Ok(Parsed::SteamId(text.to_string()));
    }

    let lower = text.to_lowercase();
    if !lower.contains("steamcommunity.com") {
        if text.contains('/') || text.contains('.') {
            bail!("That does not look like a Steam Community profile URL.");
        }
        return Ok(Parsed::Vanity(text.trim_matches('/').to_string()));
    }

    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        text.to_string()
    } else {
        format!("https://{text}")
    };
    let url = Url::parse(&with_scheme).context("parsing that URL")?;
    if !url
        .host_str()
        .unwrap_or("")
        .to_lowercase()
        .contains("steamcommunity.com")
    {
        bail!("Only steamcommunity.com profile URLs are supported.");
    }
    let parts: Vec<&str> = url
        .path_segments()
        .map(|segments| segments.filter(|part| !part.is_empty()).collect())
        .unwrap_or_default();
    let Some(first) = parts.first() else {
        bail!("That URL does not point at a profile.");
    };
    match *first {
        "profiles" => {
            let steamid = parts.get(1).copied().unwrap_or("");
            if !is_steamid64(steamid) {
                bail!("The SteamID64 in that URL looks invalid.");
            }
            Ok(Parsed::SteamId(steamid.to_string()))
        }
        "id" => {
            let vanity = parts.get(1).copied().unwrap_or("");
            if vanity.is_empty() {
                bail!("That custom URL is missing its name.");
            }
            Ok(Parsed::Vanity(vanity.to_string()))
        }
        "my" => Ok(Parsed::My),
        _ => bail!("Use a /profiles/<steamid64> or /id/<custom-name> profile URL."),
    }
}

fn xml_text(doc: &roxmltree::Document, tag: &str) -> Option<String> {
    doc.descendants()
        .find(|node| node.has_tag_name(tag))
        .and_then(|node| node.text())
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn get_text(client: &Client, url: &str) -> Result<String> {
    let response = client
        .get(url)
        .timeout(Duration::from_secs(25))
        .send()
        .with_context(|| format!("reaching {url}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        bail!("That profile does not exist.");
    }
    if !response.status().is_success() {
        bail!("Steam returned HTTP {}.", response.status());
    }
    Ok(response.text()?)
}

fn resolve_vanity(client: &Client, vanity: &str) -> Result<String> {
    let vanity_encoded = percent_encoding::utf8_percent_encode(
        vanity,
        percent_encoding::NON_ALPHANUMERIC,
    )
    .to_string();
    let text = get_text(
        client,
        &format!("{COMMUNITY}/id/{vanity_encoded}/?xml=1&l=english"),
    )?;
    let doc = roxmltree::Document::parse(&text).context("parsing the profile XML")?;
    let steamid = xml_text(&doc, "steamID64").unwrap_or_default();
    if !is_steamid64(&steamid) {
        let error = xml_text(&doc, "error").unwrap_or_else(|| "Could not resolve that custom URL.".into());
        bail!("{error}");
    }
    Ok(steamid)
}

fn resolve_my(client: &Client) -> Result<String> {
    let response = client
        .get(format!("{COMMUNITY}/my/"))
        .timeout(Duration::from_secs(25))
        .send()?;
    let final_url = response.url().to_string();
    let re = regex::Regex::new(r"/profiles/(\d{17})")?;
    if let Some(caps) = re.captures(&final_url) {
        return Ok(caps[1].to_string());
    }
    let re = regex::Regex::new(r"/id/([^/?#]+)")?;
    if let Some(caps) = re.captures(&final_url) {
        return resolve_vanity(client, &caps[1]);
    }
    bail!("Could not work out your own profile URL.")
}

fn parse_profile(text: &str, steamid: &str) -> Result<Profile> {
    let doc = roxmltree::Document::parse(text).context("parsing the profile XML")?;
    let name = xml_text(&doc, "steamID").ok_or_else(|| {
        anyhow!(
            "Could not read that profile's name.{}",
            xml_text(&doc, "error")
                .map(|error| format!(" {error}"))
                .unwrap_or_default()
        )
    })?;
    let avatar = xml_text(&doc, "avatarFull")
        .or_else(|| xml_text(&doc, "avatarMedium"))
        .unwrap_or_default();
    Ok(Profile {
        steamid: steamid.to_string(),
        name,
        avatar,
    })
}

pub fn fetch_profile(client: &Client, input: &str) -> Result<Profile> {
    let steamid = match parse_input(input)? {
        Parsed::SteamId(id) => id,
        Parsed::Vanity(vanity) => resolve_vanity(client, &vanity)?,
        Parsed::My => resolve_my(client)?,
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis())
        .unwrap_or(0);
    let text = get_text(
        client,
        &format!("{COMMUNITY}/profiles/{steamid}/?xml=1&l=english&t={stamp}"),
    )?;
    parse_profile(&text, &steamid)
}

pub fn fetch_profile_settled(
    client: &Client,
    steamid: &str,
    old_name: &str,
    old_avatar: &str,
    expect_name: bool,
    expect_avatar: bool,
) -> Result<Profile> {
    let mut fresh = fetch_profile(client, steamid)?;
    for _ in 0..5 {
        let name_ok = !expect_name || fresh.name != old_name;
        let avatar_ok = !expect_avatar || fresh.avatar != old_avatar;
        if name_ok && avatar_ok {
            break;
        }
        std::thread::sleep(Duration::from_millis(700));
        fresh = fetch_profile(client, steamid)?;
    }
    Ok(fresh)
}

pub fn download_image(client: &Client, url: &str) -> Result<Vec<u8>> {
    if url.is_empty() {
        bail!("That profile has no avatar to copy.");
    }
    let response = client
        .get(url)
        .timeout(Duration::from_secs(30))
        .send()
        .context("downloading the avatar")?;
    if !response.status().is_success() {
        bail!("Could not download the avatar (HTTP {}).", response.status());
    }
    let bytes = response.bytes()?.to_vec();
    if bytes.len() > MAX_IMAGE_BYTES {
        bail!("That avatar image is too large.");
    }
    Ok(bytes)
}

pub fn prepare_avatar(raw: &[u8]) -> Result<(Vec<u8>, String, String)> {
    let format = image::guess_format(raw).context("reading the profile picture")?;
    if format == image::ImageFormat::Gif && raw.len() <= 1_000_000 {
        return Ok((raw.to_vec(), "avatar.gif".into(), "image/gif".into()));
    }

    let image = image::load_from_memory(raw)
        .context("decoding the profile picture")?
        .resize_to_fill(184, 184, image::imageops::FilterType::Lanczos3);
    let rgb = image.to_rgb8();
    let mut out = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 92);
    encoder.encode(
        rgb.as_raw(),
        rgb.width(),
        rgb.height(),
        image::ExtendedColorType::Rgb8,
    )?;
    Ok((out, "avatar.jpg".into(), "image/jpeg".into()))
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

pub fn save_profile(
    client: &Client,
    steamid: &str,
    sessionid: &str,
    new_name: Option<&str>,
    new_custom_url: Option<&str>,
) -> Result<String> {
    let page = get_text(
        client,
        &format!("{COMMUNITY}/profiles/{steamid}/edit/info"),
    )
    .context("opening the profile editor")?;

    let patterns = [
        r#"id="profile_edit_config"[^>]*data-profile-edit="([^"]*)""#,
        r#"data-profile-edit="([^"]*)"[^>]*id="profile_edit_config""#,
    ];
    let mut raw = None;
    for pattern in patterns {
        let re = regex::Regex::new(pattern)?;
        if let Some(captures) = re.captures(&page) {
            raw = Some(captures[1].to_string());
            break;
        }
    }
    let raw = raw.ok_or_else(|| anyhow!("Steam did not return your profile settings."))?;
    let decoded = quick_xml::escape::unescape(&raw)
        .map_err(|error| anyhow!("decoding profile settings: {error}"))?
        .to_string();
    let config: Value = serde_json::from_str(&decoded).context("parsing profile settings")?;

    let location = config.get("LocationData").cloned().unwrap_or(Value::Null);
    let mut values: HashMap<String, String> = HashMap::new();
    values.insert("sessionID".into(), sessionid.into());
    values.insert("type".into(), "profileSave".into());
    values.insert(
        "personaName".into(),
        config.get("strPersonaName").and_then(|v| v.as_str()).unwrap_or("").into(),
    );
    values.insert(
        "real_name".into(),
        config.get("strRealName").and_then(|v| v.as_str()).unwrap_or("").into(),
    );
    values.insert(
        "summary".into(),
        config.get("strSummary").and_then(|v| v.as_str()).unwrap_or("").into(),
    );
    values.insert(
        "country".into(),
        location.get("locCountryCode").and_then(|v| v.as_str()).unwrap_or("").into(),
    );
    values.insert(
        "state".into(),
        location.get("locStateCode").and_then(|v| v.as_str()).unwrap_or("").into(),
    );
    values.insert(
        "city".into(),
        location.get("locCityCode").and_then(|v| v.as_str()).unwrap_or("").into(),
    );
    values.insert(
        "customURL".into(),
        config.get("strCustomURL").and_then(|v| v.as_str()).unwrap_or("").into(),
    );
    values.insert("json".into(), "1".into());

    if let Some(name) = new_name {
        values.insert("personaName".into(), name.to_string());
    }
    if let Some(url) = new_custom_url {
        values.insert("customURL".into(), url.to_string());
    }

    let fallback_name = values.get("personaName").cloned().unwrap_or_default();

    for index in 0..3 {
        let link = config
            .get("rgWebLinks")
            .and_then(|links| links.get(index))
            .unwrap_or(&Value::Null);
        values.insert(
            format!("weblink_{}_title", index + 1),
            link.get("strTitle").and_then(|v| v.as_str()).unwrap_or("").into(),
        );
        values.insert(
            format!("weblink_{}_url", index + 1),
            link.get("strURL").and_then(|v| v.as_str()).unwrap_or("").into(),
        );
    }

    let response = client
        .post(format!("{COMMUNITY}/profiles/{steamid}/edit"))
        .form(&values)
        .timeout(Duration::from_secs(30))
        .send()
        .context("saving the name")?;
    if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        bail!("Steam is rate-limiting name changes. Wait a minute.");
    }
    let body: Value = response.json().context("reading Steam's name response")?;
    if !truthy(body.get("success")) {
        bail!(
            "{}",
            body.get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Steam rejected the name change.")
        );
    }
    Ok(body
        .get("personaName")
        .and_then(|v| v.as_str())
        .unwrap_or(&fallback_name)
        .to_string())
}

pub fn set_persona_name(
    client: &Client,
    steamid: &str,
    sessionid: &str,
    new_name: &str,
) -> Result<String> {
    save_profile(client, steamid, sessionid, Some(new_name), None)
}

pub fn set_avatar(
    client: &Client,
    steamid: &str,
    sessionid: &str,
    data: Vec<u8>,
    filename: &str,
    content_type: &str,
) -> Result<String> {
    let part = Part::bytes(data.clone())
        .file_name(filename.to_string())
        .mime_str(content_type)?;
    let form = Form::new()
        .text("MAX_FILE_SIZE", data.len().to_string())
        .text("type", "player_avatar_image")
        .text("sId", steamid.to_string())
        .text("sessionid", sessionid.to_string())
        .text("doSub", "1")
        .text("json", "1")
        .part("avatar", part);

    let response = client
        .post(format!("{COMMUNITY}/actions/FileUploader"))
        .multipart(form)
        .timeout(Duration::from_secs(60))
        .send()
        .context("uploading the avatar")?;
    if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        bail!("Steam is rate-limiting avatar uploads. Wait a minute.");
    }
    let body: Value = response.json().context("reading Steam's avatar response")?;
    if !truthy(body.get("success")) {
        bail!(
            "{}",
            body.get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("Steam rejected the avatar.")
        );
    }
    Ok(body
        .get("images")
        .and_then(|images| images.get("full"))
        .and_then(|full| full.as_str())
        .unwrap_or("")
        .to_string())
}

// --------------------------------------------------------------------------- random
const GROUPS: &[&str] = &[
    "SteamUniverse",
    "steamcommunity",
    "steamgifts",
    "steamdb",
    "tf2",
    "dota2",
    "csgo",
    "gmod",
    "rust",
    "warframe",
    "terraria",
    "stardewvalley",
    "skyrim",
    "rocketleague",
    "gtav",
    "pcgamer",
];

const REVIEW_APPS: &[&str] = &[
    "730", "570", "440", "578080", "1172470", "236390", "238960", "413150",
    "105600", "489830", "271590", "252490", "359550", "1091500", "1599340",
    "1245620",
];
static GROUP_PAGES: OnceLock<Mutex<HashMap<String, usize>>> = OnceLock::new();

fn group_pages(client: &Client, group: &str) -> Result<usize> {
    let cache = GROUP_PAGES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(pages) = cache.lock().unwrap().get(group).copied() {
        return Ok(pages);
    }
    let text = get_text(
        client,
        &format!("{COMMUNITY}/groups/{group}/memberslistxml/?xml=1&p=1"),
    )?;
    let doc = roxmltree::Document::parse(&text).context("parsing the group list")?;
    let pages = xml_text(&doc, "totalPages")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(1)
        .max(1);
    cache.lock().unwrap().insert(group.to_string(), pages);
    Ok(pages)
}

fn group_members(client: &Client, group: &str, page: usize) -> Result<Vec<String>> {
    let text = get_text(
        client,
        &format!("{COMMUNITY}/groups/{group}/memberslistxml/?xml=1&p={page}"),
    )?;
    let doc = roxmltree::Document::parse(&text).context("parsing group members")?;
    Ok(doc
        .descendants()
        .filter(|node| node.has_tag_name("steamID64"))
        .filter_map(|node| node.text())
        .map(|text| text.trim().to_string())
        .filter(|text| is_steamid64(text))
        .collect())
}

fn review_members(client: &Client) -> Result<Vec<String>> {
    let app = REVIEW_APPS
        .choose(&mut rand::thread_rng())
        .copied()
        .unwrap_or("730");
    let page = rand::Rng::gen_range(&mut rand::thread_rng(), 1..=25);
    let text = get_text(
        client,
        &format!(
            "{COMMUNITY}/app/{app}/reviews/?browsefilter=mostrecent&p={page}&l=english"
        ),
    )?;
    let regex = Regex::new(r#"/profiles/(\d{17})/"#)
        .context("building the review parser")?;
    let mut ids: Vec<String> = regex
        .captures_iter(&text)
        .filter_map(|capture| capture.get(1).map(|value| value.as_str().to_string()))
        .filter(|id| is_steamid64(id))
        .collect();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        bail!("no reviewers found on that page");
    }
    Ok(ids)
}

pub fn random_profile(client: &Client, exclude: &HashSet<String>) -> Result<Profile> {
    let mut last_error: Option<String> = None;

    for _ in 0..8 {
        let group = GROUPS.choose(&mut rand::thread_rng()).copied().unwrap_or(GROUPS[0]);
        let result = (|| -> Result<Profile> {
            let pages = group_pages(client, group)?;
            let page = rand::Rng::gen_range(&mut rand::thread_rng(), 1..=pages.min(2000));
            let mut members = group_members(client, group, page)?;
            if members.is_empty() {
                bail!("empty group page");
            }
            members.shuffle(&mut rand::thread_rng());
            for steamid in members.into_iter().take(4) {
                if exclude.contains(&steamid) {
                    continue;
                }
                if let Ok(profile) = fetch_profile(client, &steamid) {
                    if !exclude.contains(&profile.steamid)
                        && !profile.avatar.is_empty()
                        && download_image(client, &profile.avatar).is_ok()
                    {
                        return Ok(profile);
                    }
                }
            }
            bail!("no usable profile on that page")
        })();
        match result {
            Ok(profile) => return Ok(profile),
            Err(error) => {
                let text = error.to_string();
                last_error = Some(text.clone());
                if text.contains("429") {
                    break;
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        }
    }

    if let Ok(mut members) = review_members(client) {
        members.shuffle(&mut rand::thread_rng());
        for steamid in members.into_iter().take(6) {
            if exclude.contains(&steamid) {
                continue;
            }
            if let Ok(profile) = fetch_profile(client, &steamid) {
                if !exclude.contains(&profile.steamid)
                    && !profile.avatar.is_empty()
                    && download_image(client, &profile.avatar).is_ok()
                {
                    return Ok(profile);
                }
            }
        }
    }

    bail!(
        "Could not grab a random profile; try again.{}",
        last_error
            .map(|error| format!(" ({error})"))
            .unwrap_or_default()
    )
}

pub fn name_history(
    client: &Client,
    steamid: &str,
    current_name: &str,
) -> Result<Vec<Alias>> {
    let response = client
        .get(format!("{COMMUNITY}/profiles/{steamid}/ajaxaliases/"))
        .timeout(Duration::from_secs(20))
        .send()
        .context("reading name history")?;
    if !response.status().is_success() {
        return Ok(Vec::new());
    }
    let rows: Value = response.json().unwrap_or(Value::Array(Vec::new()));
    let mut aliases = Vec::new();
    let mut seen = HashSet::new();
    if let Some(rows) = rows.as_array() {
        for row in rows {
            let name = row
                .get("newname")
                .and_then(|value| value.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() || name == current_name {
                continue;
            }
            if !seen.insert(name.to_lowercase()) {
                continue;
            }
            aliases.push(Alias {
                name,
                changed: row
                    .get("timechanged")
                    .and_then(|value| value.as_str())
                    .unwrap_or("")
                    .to_string(),
            });
        }
    }
    Ok(aliases)
}

fn random_vanity<R: Rng + ?Sized>(rng: &mut R, len: usize) -> String {
    const CHARS: &[u8] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    let mut out = String::with_capacity(len);
    out.push((b'a' + rng.gen_range(0..26)) as char);
    for _ in 1..len {
        out.push(CHARS[rng.gen_range(0..CHARS.len())] as char);
    }
    out
}

fn custom_url_available(client: &Client, candidate: &str) -> Result<bool> {
    let response = client
        .get(format!("{COMMUNITY}/id/{candidate}/?xml=1"))
        .timeout(Duration::from_secs(20))
        .send()
        .context("checking custom URL availability")?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(true);
    }
    if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        bail!("Steam is rate-limiting custom URL checks. Wait a minute.");
    }
    if !response.status().is_success() {
        return Ok(false);
    }
    let text = response.text()?;
    Ok(!text.contains("<steamID64>"))
}

/// Random 12-character custom URL. If Steam says it is taken, three
/// characters are changed and the new candidate is checked again.
pub fn random_custom_url(client: &Client, avoid: &str) -> Result<String> {
    let mut rng = rand::thread_rng();
    let mut candidate = random_vanity(&mut rng, 12);

    for _ in 0..10 {
        if candidate != avoid && custom_url_available(client, &candidate)? {
            return Ok(candidate);
        }
        let mut chars: Vec<char> = candidate.chars().collect();
        for _ in 0..3 {
            let index = rng.gen_range(0..chars.len());
            chars[index] = if index == 0 {
                (b'a' + rng.gen_range(0..26)) as char
            } else {
                b"abcdefghijklmnopqrstuvwxyz0123456789"[rng.gen_range(0..36)] as char
            };
        }
        candidate = chars.into_iter().collect();
    }

    bail!("Could not find an available custom URL after 10 tries; run it again.")
}
