//! Flat, native egui front-end.
use std::collections::HashSet;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use egui::{Color32, RichText, TextureHandle};
use rand::seq::SliceRandom;

use crate::api::{self, Alias, Profile};
use crate::session::{self, Session};

const BG: Color32 = Color32::from_rgb(21, 23, 26);
const PANEL: Color32 = Color32::from_rgb(26, 28, 32);
const FIELD: Color32 = Color32::from_rgb(16, 18, 21);
const TEXT: Color32 = Color32::from_rgb(226, 228, 231);
const MUTED: Color32 = Color32::from_rgb(138, 143, 150);
const DIM: Color32 = Color32::from_rgb(90, 95, 102);
const LINE: Color32 = Color32::from_rgb(43, 46, 51);
const GREEN: Color32 = Color32::from_rgb(106, 168, 92);
const RED: Color32 = Color32::from_rgb(210, 104, 104);

#[derive(Clone)]
struct LogLine {
    text: String,
    color: Color32,
}

#[derive(Clone)]
struct MixData {
    name_profile: Option<Profile>,
    pic_profile: Option<Profile>,
    pic_bytes: Option<Vec<u8>>,
    url: Option<String>,
    data: Option<Vec<u8>>,
    filename: Option<String>,
    mime: Option<String>,
}

#[derive(Clone)]
struct PicData {
    profile: Profile,
    data: Vec<u8>,
    filename: String,
    mime: String,
}

#[derive(Clone)]
struct DoneInfo {
    fresh: Profile,
    lines: Vec<String>,
}

#[derive(Clone)]
enum Confirm {
    Clone(Option<Profile>),
    PastName {
        name: String,
        changed: String,
        source: String,
    },
}

#[derive(Clone, Copy, Debug)]
enum Which {
    Me,
    Target,
}

enum Msg {
    Session(Result<Session, String>),
    CookieSession(Result<Session, String>),
    Target(Result<Profile, String>),
    Mix(Result<MixData, String>),
    PastName(Result<(Vec<Alias>, String), String>),
    Picture(Result<PicData, String>),
    Done(Result<DoneInfo, String>),
    Texture(Which, Vec<u8>),
}

enum Action {
    Fetch,
    RandomTarget,
    Clone,
    RandomMix,
    PastName,
    RandomPicture,
}

pub struct App {
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    session: Option<Session>,
    session_error: Option<String>,
    target: Option<Profile>,
    url: String,
    copy_name: bool,
    copy_avatar: bool,
    copy_url: bool,
    busy: bool,
    status: String,
    log: Vec<LogLine>,
    me_tex: Option<TextureHandle>,
    target_tex: Option<TextureHandle>,
    mix_pic_tex: Option<TextureHandle>,
    confirm: Option<Confirm>,
    mix: Option<MixData>,
    picture_tex: Option<TextureHandle>,
    pending_picture: Option<PicData>,
    cookie_open: bool,
    cookie_text: String,
    cookie_error: Option<String>,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        install_style(&cc.egui_ctx);
        let (tx, rx) = channel();

        let app = Self {
            tx: tx.clone(),
            rx,
            session: None,
            session_error: None,
            target: None,
            url: String::new(),
            copy_name: true,
            copy_avatar: true,
            copy_url: false,
            busy: true,
            status: "Connecting to the Steam client…".into(),
            log: vec![LogLine {
                text: "Waiting for the Steam session…".into(),
                color: DIM,
            }],
            me_tex: None,
            target_tex: None,
            mix_pic_tex: None,
            confirm: None,
            mix: None,
            picture_tex: None,
            pending_picture: None,
            cookie_open: false,
            cookie_text: String::new(),
            cookie_error: None,
        };

        let context = cc.egui_ctx.clone();
        std::thread::spawn(move || {
            let result = session::discover_session().map_err(|error| error.to_string());
            let _ = tx.send(Msg::Session(result));
            context.request_repaint();
        });

        app
    }

    fn log(&mut self, text: impl Into<String>, color: Color32) {
        self.log.push(LogLine {
            text: text.into(),
            color,
        });
        if self.log.len() > 600 {
            self.log.remove(0);
        }
    }

    fn fail(&mut self, error: impl Into<String>) {
        self.busy = false;
        let error = error.into();
        self.status = "Idle".into();
        self.log(error.clone(), RED);
    }

    fn adopt_session(&mut self, ctx: &egui::Context, session: Session) {
        self.busy = false;
        self.session_error = None;
        self.session = Some(session.clone());
        self.status = "Idle".into();
        self.log(
            format!(
                "Connected as \"{}\" ({}) — {}",
                session.name, session.steamid, session.source
            ),
            GREEN,
        );
        spawn_texture(
            ctx,
            self.tx.clone(),
            Which::Me,
            session.client.clone(),
            session.avatar.clone(),
        );
    }

    fn drain(&mut self, ctx: &egui::Context) {
        while let Ok(message) = self.rx.try_recv() {
            match message {
                Msg::Session(result) => match result {
                    Ok(session) => self.adopt_session(ctx, session),
                    Err(error) => {
                        self.busy = false;
                        self.session_error = Some(error.clone());
                        self.status = "Not connected".into();
                        self.log(error, RED);
                    }
                },
                Msg::CookieSession(result) => match result {
                    Ok(session) => {
                        self.cookie_open = false;
                        self.adopt_session(ctx, session);
                    }
                    Err(error) => self.cookie_error = Some(error),
                },
                Msg::Texture(which, bytes) => {
                    let texture = avatar_texture(ctx, &format!("{which:?}"), &bytes);
                    match which {
                        Which::Me => self.me_tex = texture,
                        Which::Target => self.target_tex = texture,
                    }
                }
                Msg::Target(result) => {
                    self.busy = false;
                    match result {
                        Ok(profile) => {
                            self.status = "Idle".into();
                            self.log(
                                format!(
                                    "Target loaded: \"{}\" ({})",
                                    profile.name, profile.steamid
                                ),
                                MUTED,
                            );
                            self.mix = None;
                            self.mix_pic_tex = None;
                            self.pending_picture = None;
                            self.picture_tex = None;
                            if let Some(session) = self.session.clone() {
                                spawn_texture(
                                    ctx,
                                    self.tx.clone(),
                                    Which::Target,
                                    session.client.clone(),
                                    profile.avatar.clone(),
                                );
                            }
                            self.target = Some(profile);
                        }
                        Err(error) => self.fail(error),
                    }
                }
                Msg::Mix(result) => {
                    self.busy = false;
                    match result {
                        Ok(mix) => {
                            self.status = "Idle".into();
                            self.mix_pic_tex = mix
                                .pic_bytes
                                .as_deref()
                                .and_then(|bytes| avatar_texture(ctx, "mix_pic", bytes));
                            self.pending_picture = None;
                            self.picture_tex = None;
                            self.target = None;
                            self.target_tex = None;
                            self.mix = Some(mix);
                        }
                        Err(error) => self.fail(error),
                    }
                }
                Msg::PastName(result) => {
                    self.busy = false;
                    match result {
                        Ok((aliases, source)) => {
                            if aliases.is_empty() {
                                self.fail("No public past names were found.");
                            } else if let Some(alias) =
                                aliases.choose(&mut rand::thread_rng()).cloned()
                            {
                                self.confirm = Some(Confirm::PastName {
                                    name: alias.name,
                                    changed: alias.changed,
                                    source,
                                });
                            }
                        }
                        Err(error) => self.fail(error),
                    }
                }
                Msg::Picture(result) => {
                    self.busy = false;
                    match result {
                        Ok(data) => {
                            self.picture_tex = avatar_texture(ctx, "picture_preview", &data.data);
                            self.target = Some(data.profile.clone());
                            self.target_tex = self.picture_tex.clone();
                            self.pending_picture = Some(data);
                            self.mix = None;
                            self.mix_pic_tex = None;
                        }
                        Err(error) => self.fail(error),
                    }
                }
                Msg::Done(result) => {
                    self.busy = false;
                    self.status = "Idle".into();
                    match result {
                        Ok(info) => {
                            if let Some(session) = self.session.as_mut() {
                                session.name = info.fresh.name.clone();
                                session.avatar = info.fresh.avatar.clone();
                            }
                            for line in info.lines {
                                self.log(line, GREEN);
                            }
                            self.log("Done.", MUTED);
                            if let Some(session) = self.session.clone() {
                                spawn_texture(
                                    ctx,
                                    self.tx.clone(),
                                    Which::Me,
                                    session.client.clone(),
                                    info.fresh.avatar.clone(),
                                );
                            }
                        }
                        Err(error) => self.log(error, RED),
                    }
                }
            }
        }
        ctx.request_repaint();
    }

    fn refresh_session(&mut self, ctx: &egui::Context) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = "Reading the Steam client session…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let result = session::discover_session().map_err(|error| error.to_string());
            let _ = tx.send(Msg::Session(result));
            context.request_repaint();
        });
    }

    fn fetch_target(&mut self, ctx: &egui::Context) {
        let Some(session) = self.session.clone() else {
            self.fail("Connect to your Steam account first.");
            return;
        };
        if self.url.trim().is_empty() {
            self.fail("Paste a Steam profile URL first.");
            return;
        }
        self.mix = None;
        self.mix_pic_tex = None;
        self.pending_picture = None;
        self.picture_tex = None;
        self.busy = true;
        self.status = "Loading the target profile…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        let input = self.url.clone();
        std::thread::spawn(move || {
            let result = api::fetch_profile(&session.client, &input).map_err(|error| error.to_string());
            let _ = tx.send(Msg::Target(result));
            context.request_repaint();
        });
    }

    fn random_target(&mut self, ctx: &egui::Context) {
        let Some(session) = self.session.clone() else {
            self.fail("Connect to your Steam account first.");
            return;
        };
        self.mix = None;
        self.mix_pic_tex = None;
        self.pending_picture = None;
        self.picture_tex = None;
        self.busy = true;
        self.status = "Finding a random profile…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| {
                let mut exclude = HashSet::new();
                exclude.insert(session.steamid.clone());
                let profile = api::random_profile(&session.client, &exclude)?;
                let bytes = api::download_image(&session.client, &profile.avatar)?;
                Ok::<_, anyhow::Error>((profile, bytes))
            })()
            .map_err(|error| error.to_string())
            .and_then(|(profile, bytes)| {
                let _ = tx.send(Msg::Texture(Which::Target, bytes));
                Ok(profile)
            });
            let _ = tx.send(Msg::Target(result));
            context.request_repaint();
        });
    }

    fn begin_clone(&mut self, ctx: &egui::Context, target: Option<Profile>) {
        let Some(session) = self.session.clone() else {
            return;
        };
        let copy_name = self.copy_name;
        let copy_avatar = self.copy_avatar;
        let copy_url = self.copy_url;
        if !copy_name && !copy_avatar && !copy_url {
            self.fail("Tick Name, Picture or URL first.");
            return;
        }
        if (copy_name || copy_avatar) && target.is_none() {
            self.fail("Load a target profile first.");
            return;
        }
        self.busy = true;
        self.status = "Cloning…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<DoneInfo> {
                let mut lines = Vec::new();
                let target_name = target.as_ref().map(|profile| profile.name.clone());
                let target_id = target.as_ref().map(|profile| profile.steamid.clone());
                let target_avatar = target.as_ref().map(|profile| profile.avatar.clone());

                let new_url = if copy_url {
                    Some(api::random_custom_url(&session.client, "")?)
                } else {
                    None
                };

                if copy_name || new_url.is_some() {
                    api::save_profile(
                        &session.client,
                        &session.steamid,
                        &session.sessionid,
                        if copy_name { target_name.as_deref() } else { None },
                        new_url.as_deref(),
                    )?;
                    if copy_name {
                        if let Some(id) = &target_id {
                            lines.push(format!("name taken from ({id})"));
                        }
                    }
                    if let Some(url) = &new_url {
                        lines.push(format!("URL set to steamcommunity.com/id/{url}"));
                    }
                }

                if copy_avatar {
                    let url = target_avatar.as_deref().unwrap_or("");
                    let raw = api::download_image(&session.client, url)?;
                    let (data, filename, mime) = api::prepare_avatar(&raw)?;
                    api::set_avatar(
                        &session.client,
                        &session.steamid,
                        &session.sessionid,
                        data,
                        &filename,
                        &mime,
                    )?;
                    if let Some(id) = &target_id {
                        lines.push(format!("picture taken from ({id})"));
                    }
                }

                std::thread::sleep(Duration::from_millis(1400));
                let fresh = api::fetch_profile_settled(
                    &session.client,
                    &session.steamid,
                    &session.name,
                    &session.avatar,
                    copy_name,
                    copy_avatar,
                )?;
                Ok(DoneInfo { fresh, lines })
            })();
            let _ = tx.send(Msg::Done(result.map_err(|error| error.to_string())));
            context.request_repaint();
        });
    }

    fn begin_random_mix(&mut self, ctx: &egui::Context) {
        let Some(session) = self.session.clone() else {
            self.fail("Connect to your Steam account first.");
            return;
        };
        let copy_name = self.copy_name;
        let copy_avatar = self.copy_avatar;
        let copy_url = self.copy_url;
        if !copy_name && !copy_avatar && !copy_url {
            self.fail("Select Name, Picture or URL first.");
            return;
        }
        self.busy = true;
        self.status = "Randomizing selected fields…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<MixData> {
                let mut exclude = HashSet::new();
                exclude.insert(session.steamid.clone());
                let name_profile = if copy_name {
                    Some(api::random_profile(&session.client, &exclude)?)
                } else {
                    None
                };
                if let Some(profile) = &name_profile {
                    exclude.insert(profile.steamid.clone());
                }
                let pic_profile = if copy_avatar {
                    Some(api::random_profile(&session.client, &exclude)?)
                } else {
                    None
                };
                let (pic_bytes, data, filename, mime) = if let Some(profile) = &pic_profile {
                    let bytes = api::download_image(&session.client, &profile.avatar)?;
                    let (data, filename, mime) = api::prepare_avatar(&bytes)?;
                    (Some(bytes), Some(data), Some(filename), Some(mime))
                } else {
                    (None, None, None, None)
                };
                let url = if copy_url {
                    Some(api::random_custom_url(&session.client, "")?)
                } else {
                    None
                };
                Ok(MixData {
                    name_profile,
                    pic_profile,
                    pic_bytes,
                    url,
                    data,
                    filename,
                    mime,
                })
            })();
            let _ = tx.send(Msg::Mix(result.map_err(|error| error.to_string())));
            context.request_repaint();
        });
    }

    fn apply_mix(&mut self, ctx: &egui::Context, mix: MixData) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.busy = true;
        self.status = "Applying the random mix…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<DoneInfo> {
                let name = mix.name_profile.as_ref().map(|profile| profile.name.as_str());
                if name.is_some() || mix.url.is_some() {
                    api::save_profile(
                        &session.client,
                        &session.steamid,
                        &session.sessionid,
                        name,
                        mix.url.as_deref(),
                    )?;
                }
                if let (Some(data), Some(filename), Some(mime)) =
                    (&mix.data, &mix.filename, &mix.mime)
                {
                    api::set_avatar(
                        &session.client,
                        &session.steamid,
                        &session.sessionid,
                        data.clone(),
                        filename,
                        mime,
                    )?;
                }
                std::thread::sleep(Duration::from_millis(1400));
                let fresh = api::fetch_profile_settled(
                    &session.client,
                    &session.steamid,
                    &session.name,
                    &session.avatar,
                    mix.name_profile.is_some(),
                    mix.data.is_some(),
                )?;
                let mut lines = Vec::new();
                if let Some(profile) = &mix.name_profile {
                    lines.push(format!("name taken from ({})", profile.steamid));
                }
                if let Some(profile) = &mix.pic_profile {
                    lines.push(format!("picture taken from ({})", profile.steamid));
                }
                if let Some(url) = &mix.url {
                    lines.push(format!("url set to steamcommunity.com/id/{url}"));
                }
                Ok(DoneInfo { fresh, lines })
            })();
            let _ = tx.send(Msg::Done(result.map_err(|error| error.to_string())));
            context.request_repaint();
        });
    }

    fn begin_past_name(&mut self, ctx: &egui::Context) {
        let Some(session) = self.session.clone() else {
            self.fail("Connect to your Steam account first.");
            return;
        };
        self.busy = true;
        self.status = "Reading name history…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        let target = self.target.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<(Vec<Alias>, String)> {
                let mut aliases =
                    api::name_history(&session.client, &session.steamid, &session.name)?;
                let mut source = format!("your history ({})", session.steamid);
                if aliases.is_empty() {
                    if let Some(target) = target {
                        aliases =
                            api::name_history(&session.client, &target.steamid, &target.name)?;
                        source = target.source_label();
                    }
                }
                if aliases.is_empty() {
                    let mut exclude = HashSet::new();
                    exclude.insert(session.steamid.clone());
                    let other = api::random_profile(&session.client, &exclude)?;
                    aliases = api::name_history(&session.client, &other.steamid, &other.name)?;
                    source = other.source_label();
                }
                Ok((aliases, source))
            })();
            let _ = tx.send(Msg::PastName(result.map_err(|error| error.to_string())));
            context.request_repaint();
        });
    }

    fn apply_past_name(&mut self, ctx: &egui::Context, name: String, source: String) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.busy = true;
        self.status = "Setting the past name…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<DoneInfo> {
                api::set_persona_name(
                    &session.client,
                    &session.steamid,
                    &session.sessionid,
                    &name,
                )?;
                std::thread::sleep(Duration::from_millis(1000));
                let fresh = api::fetch_profile_settled(
                    &session.client,
                    &session.steamid,
                    &session.name,
                    &session.avatar,
                    true,
                    false,
                )?;
                let source_id = regex::Regex::new(r"\((\d{17})\)")
                    .ok()
                    .and_then(|re| re.captures(&source).map(|caps| caps[1].to_string()))
                    .unwrap_or_else(|| session.steamid.clone());
                Ok(DoneInfo {
                    fresh,
                    lines: vec![format!("name taken from ({source_id})")],
                })
            })();
            let _ = tx.send(Msg::Done(result.map_err(|error| error.to_string())));
            context.request_repaint();
        });
    }

    fn begin_random_picture(&mut self, ctx: &egui::Context) {
        let Some(session) = self.session.clone() else {
            self.fail("Connect to your Steam account first.");
            return;
        };
        self.busy = true;
        self.status = "Finding a random picture…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<PicData> {
                let mut exclude = HashSet::new();
                exclude.insert(session.steamid.clone());
                let profile = api::random_profile(&session.client, &exclude)?;
                let raw = api::download_image(&session.client, &profile.avatar)?;
                let (data, filename, mime) = api::prepare_avatar(&raw)?;
                Ok(PicData {
                    profile,
                    data,
                    filename,
                    mime,
                })
            })();
            let _ = tx.send(Msg::Picture(result.map_err(|error| error.to_string())));
            context.request_repaint();
        });
    }

    fn apply_picture(&mut self, ctx: &egui::Context, picture: PicData) {
        let Some(session) = self.session.clone() else {
            return;
        };
        self.busy = true;
        self.status = "Uploading the random picture…".into();
        let tx = self.tx.clone();
        let context = ctx.clone();
        std::thread::spawn(move || {
            let result = (|| -> anyhow::Result<DoneInfo> {
                api::set_avatar(
                    &session.client,
                    &session.steamid,
                    &session.sessionid,
                    picture.data.clone(),
                    &picture.filename,
                    &picture.mime,
                )?;
                std::thread::sleep(Duration::from_millis(1200));
                let fresh = api::fetch_profile_settled(
                    &session.client,
                    &session.steamid,
                    &session.name,
                    &session.avatar,
                    false,
                    true,
                )?;
                Ok(DoneInfo {
                    fresh,
                    lines: vec![format!(
                        "picture taken from ({})",
                        picture.profile.steamid
                    )],
                })
            })();
            let _ = tx.send(Msg::Done(result.map_err(|error| error.to_string())));
            context.request_repaint();
        });
    }

    fn request_apply(&mut self, ctx: &egui::Context) {
        if self.busy || self.confirm.is_some() {
            return;
        }
        if let Some(mix) = self.mix.take() {
            self.apply_mix(ctx, mix);
        } else {
            self.confirm = Some(Confirm::Clone(self.target.clone()));
        }
    }

    fn header(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("header")
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(64.0, 16.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("Steam Profile Cloner").size(20.0).strong().color(TEXT));
                        ui.label(
                            RichText::new("Mirror a Steam profile's name and picture")
                                .size(11.0)
                                .color(MUTED),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if self.busy {
                            ui.spinner();
                        }
                        let (color, label) = if self.session.is_some() {
                            (GREEN, "connected")
                        } else if self.session_error.is_some() {
                            (RED, "not connected")
                        } else {
                            (DIM, "connecting")
                        };
                        ui.label(RichText::new(label).size(11.0).color(color));
                        let (rect, _) =
                            ui.allocate_exact_size(egui::vec2(9.0, 9.0), egui::Sense::hover());
                        ui.painter().circle_filled(rect.center(), 4.0, color);
                    });
                });
            });
    }

    fn footer(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("footer")
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(64.0, 10.0)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    let source = self
                        .session
                        .as_ref()
                        .map(|session| format!("Session: {}", session.source))
                        .unwrap_or_else(|| "Session: not connected".into());
                    ui.label(RichText::new(source).size(10.0).color(DIM));
                    ui.label(
                        RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                            .size(10.0)
                            .color(DIM),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.link(RichText::new("Paste cookie").size(10.0)).clicked() {
                            self.cookie_open = true;
                        }
                        ui.add_space(6.0);
                        if ui.link(RichText::new("Refresh").size(10.0)).clicked() {
                            let context = ctx.clone();
                            self.refresh_session(&context);
                        }
                    });
                });
            });
    }

    fn body(&mut self, ctx: &egui::Context) {
        let mut action: Option<Action> = None;

        egui::CentralPanel::default()
            .frame(
                egui::Frame::none()
                    .fill(BG)
                    .inner_margin(egui::Margin::symmetric(64.0, 4.0)),
            )
            .show(ctx, |ui| {
                section(ui, "TARGET");
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let width = (ui.available_width() - 210.0).max(220.0);
                    ui.add(
                        egui::TextEdit::singleline(&mut self.url)
                            .hint_text("steamcommunity.com/id/name or /profiles/7656...")
                            .desired_width(width),
                    );
                    if ui
                        .add(egui::Button::new("Fetch").min_size(egui::vec2(64.0, 26.0)))
                        .clicked()
                    {
                        action = Some(Action::Fetch);
                    }
                    if ui
                        .add(
                            egui::Button::new("Random profile")
                                .min_size(egui::vec2(112.0, 26.0)),
                        )
                        .on_hover_text("Load one random person's profile into TARGET")
                        .clicked()
                    {
                        action = Some(Action::RandomTarget);
                    }
                });

                ui.add_space(14.0);
                ui.separator();
                ui.add_space(12.0);

                let me = self.session.as_ref().map(|session| Profile {
                    steamid: session.steamid.clone(),
                    name: session.name.clone(),
                    avatar: session.avatar.clone(),
                });
                ui.columns(2, |columns| {
                    account_block(
                        &mut columns[0],
                        "ACCOUNT",
                        me.as_ref(),
                        self.me_tex.as_ref(),
                        "Not connected",
                    );
                    account_block(
                        &mut columns[1],
                        "TARGET",
                        self.target.as_ref(),
                        self.target_tex.as_ref(),
                        "No profile loaded",
                    );
                });

                ui.add_space(12.0);
                ui.separator();
                ui.add_space(10.0);

                ui.horizontal(|ui| {
                    ui.checkbox(&mut self.copy_name, "Name");
                    ui.add_space(6.0);
                    ui.checkbox(&mut self.copy_avatar, "Picture");
                    ui.add_space(6.0);
                    ui.checkbox(&mut self.copy_url, "URL (random)")
                        .on_hover_text("Also set a new random custom URL — off by default");
                });
                ui.add_space(10.0);

                let ready = self.session.is_some() && !self.busy;
                ui.horizontal(|ui| {
                    if self.mix.is_none() {
                        let can_apply = ready && (self.target.is_some() || self.copy_url);
                        let fill = if can_apply {
                            Color32::from_rgb(58, 117, 162)
                        } else {
                            Color32::from_rgb(38, 42, 48)
                        };
                        let text = if can_apply { Color32::WHITE } else { DIM };
                        let button = egui::Button::new(
                            RichText::new("Apply").size(12.0).strong().color(text),
                        )
                        .min_size(egui::vec2(96.0, 30.0))
                        .fill(fill);
                        if ui
                            .add_enabled(can_apply, button)
                            .on_hover_text("Clone the selected target details")
                            .clicked()
                        {
                            action = Some(Action::Clone);
                        }
                    }
                    if ui
                        .add_enabled(ready, egui::Button::new("Randomize Selected"))
                        .on_hover_text("Randomize only the checked fields")
                        .clicked()
                    {
                        action = Some(Action::RandomMix);
                    }
                    if ui
                        .add_enabled(ready, egui::Button::new("Past name"))
                        .on_hover_text("Random name from public name history")
                        .clicked()
                    {
                        action = Some(Action::PastName);
                    }
                    if ui
                        .add_enabled(ready, egui::Button::new("Random picture"))
                        .clicked()
                    {
                        action = Some(Action::RandomPicture);
                    }
                });

                ui.add_space(10.0);
                self.mix_panel(ui);
                self.picture_panel(ui);
                ui.separator();
                ui.add_space(6.0);
                section(ui, "LOG");
                let height = 110.0;
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .auto_shrink([false, false])
                    .max_height(height)
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for line in &self.log {
                            ui.label(
                                RichText::new(&line.text)
                                    .monospace()
                                    .size(10.5)
                                    .color(line.color),
                            );
                        }
                    });
            });

        if let Some(action) = action {
            let context = ctx.clone();
            match action {
                Action::Fetch => self.fetch_target(&context),
                Action::RandomTarget => self.random_target(&context),
                Action::Clone => self.request_apply(&context),
                Action::RandomMix => self.begin_random_mix(&context),
                Action::PastName => self.begin_past_name(&context),
                Action::RandomPicture => self.begin_random_picture(&context),
            }
        }

        self.confirm_window(ctx);
        self.cookie_window(ctx);
    }

    fn mix_panel(&mut self, ui: &mut egui::Ui) {
        let Some(mix) = self.mix.clone() else {
            return;
        };
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(8.0);
        section(ui, "RANDOM MIX");
        ui.add_space(6.0);
        let has_pic = self.mix_pic_tex.is_some();
        ui.horizontal(|ui| {
            if has_pic {
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(88.0, 88.0), egui::Sense::hover());
                if let Some(texture) = self.mix_pic_tex.as_ref() {
                    ui.painter().image(
                        texture.id(),
                        rect,
                        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
                ui.add_space(10.0);
            }
            ui.vertical(|ui| {
                let heading = mix
                    .name_profile
                    .as_ref()
                    .map(|profile| profile.name.clone())
                    .or_else(|| mix.url.as_ref().map(|_| "Custom URL".to_string()))
                    .unwrap_or_else(|| "New avatar".to_string());
                ui.label(RichText::new(heading).size(22.0).strong().color(TEXT));
                ui.add_space(2.0);
                if let Some(profile) = &mix.name_profile {
                    source_id_line(ui, "name taken from", &profile.steamid);
                }
                if let Some(profile) = &mix.pic_profile {
                    source_id_line(ui, "picture taken from", &profile.steamid);
                }
                if let Some(url) = &mix.url {
                    ui.label(
                        RichText::new(format!("url: steamcommunity.com/id/{url}"))
                            .size(10.5)
                            .color(MUTED),
                    );
                }
            });
        });
        ui.add_space(8.0);
        let mut reroll = false;
        let mut cancel = false;
        let mut apply = false;
        let ready = !self.busy;
        ui.horizontal(|ui| {
            if ui.add_enabled(ready, egui::Button::new("Reroll")).clicked() {
                reroll = true;
            }
            if ui.add_enabled(ready, egui::Button::new("Cancel")).clicked() {
                cancel = true;
            }
            if !ready {
                ui.add_space(6.0);
                ui.spinner();
                ui.label(RichText::new("rolling…").size(10.0).color(MUTED));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let fill = if ready {
                    Color32::from_rgb(58, 117, 162)
                } else {
                    Color32::from_rgb(38, 42, 48)
                };
                let text = if ready { Color32::WHITE } else { DIM };
                let button = egui::Button::new(
                    RichText::new("Apply").size(12.0).strong().color(text),
                )
                .min_size(egui::vec2(96.0, 30.0))
                .fill(fill);
                if ui
                    .add_enabled(ready, button)
                    .on_hover_text("Apply this random selection")
                    .clicked()
                {
                    apply = true;
                }
            });
        });
        if reroll {
            let context = ui.ctx().clone();
            self.begin_random_mix(&context);
        } else if cancel {
            self.mix = None;
        } else if apply {
            let context = ui.ctx().clone();
            self.request_apply(&context);
        }
    }

    fn picture_panel(&mut self, ui: &mut egui::Ui) {
        let Some(picture) = self.pending_picture.clone() else {
            return;
        };
        ui.add_space(8.0);
        ui.separator();
        ui.add_space(8.0);
        let mut apply = false;
        let mut cancel = false;
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(56.0, 56.0), egui::Sense::hover());
            if let Some(texture) = self.picture_tex.as_ref() {
                ui.painter().image(
                    texture.id(),
                    rect,
                    egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            } else {
                ui.painter().circle_filled(rect.center(), 28.0, FIELD);
            }
            ui.vertical(|ui| {
                source_id_line(ui, "picture taken from", &picture.profile.steamid);
                ui.horizontal(|ui| {
                    if ui.button("Apply picture").clicked() {
                        apply = true;
                    }
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                });
            });
        });
        if apply {
            self.pending_picture = None;
            let context = ui.ctx().clone();
            self.apply_picture(&context, picture);
        } else if cancel {
            self.pending_picture = None;
        }
    }

    fn confirm_window(&mut self, ctx: &egui::Context) {
        let Some(confirm) = self.confirm.clone() else {
            return;
        };
        let copy_name = self.copy_name;
        let copy_avatar = self.copy_avatar;
        let copy_url = self.copy_url;
        let mut open = true;
        let mut apply = false;
        let mut cancel = false;

        egui::Window::new("Confirm")
            .open(&mut open)
            .resizable(false)
            .collapsible(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_min_width(360.0);
                match &confirm {
                    Confirm::Clone(profile) => {
                        let title = match profile {
                            Some(profile) => format!("Clone {}?", profile.source_label()),
                            None => "Set a random custom URL?".to_string(),
                        };
                        ui.label(RichText::new(title).size(13.0).color(TEXT));
                        ui.add_space(4.0);
                        let mut parts = Vec::new();
                        if copy_name {
                            parts.push("display name");
                        }
                        if copy_avatar {
                            parts.push("picture");
                        }
                        if copy_url {
                            parts.push("custom URL (random)");
                        }
                        let text = if parts.is_empty() {
                            "Nothing selected.".to_string()
                        } else {
                            format!("This replaces your {}.", parts.join(", "))
                        };
                        ui.label(RichText::new(text).size(10.5).color(MUTED));
                    }
                    Confirm::PastName {
                        name,
                        changed,
                        source,
                    } => {
                        ui.label(format!("Set your name to \"{name}\"?"));
                        ui.add_space(2.0);
                        ui.label(RichText::new(format!("Source: {source}")).size(10.5).color(MUTED));
                        if !changed.is_empty() {
                            ui.label(
                                RichText::new(format!("Previously used: {changed}"))
                                    .size(10.5)
                                    .color(DIM),
                            );
                        }
                    }
                }

                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        cancel = true;
                    }
                    if ui
                        .add(egui::Button::new(RichText::new("Apply").strong()))
                        .clicked()
                    {
                        apply = true;
                    }
                });
            });

        if apply {
            self.confirm = None;
            match confirm {
                Confirm::Clone(profile) => {
                    let context = ctx.clone();
                    self.begin_clone(&context, profile);
                }
                Confirm::PastName { name, source, .. } => {
                    let context = ctx.clone();
                    self.apply_past_name(&context, name, source);
                }
            }
        } else if cancel || !open {
            self.confirm = None;
        }
    }

    fn cookie_window(&mut self, ctx: &egui::Context) {
        if !self.cookie_open {
            return;
        }
        let mut open = true;
        let mut use_cookie = false;

        egui::Window::new("Paste a Steam cookie")
            .open(&mut open)
            .resizable(true)
            .collapsible(false)
            .default_width(560.0)
            .show(ctx, |ui| {
                ui.label(
                    RichText::new(
                        "If the Steam client session cannot be read: open steamcommunity.com in a browser, sign in, then copy steamLoginSecure (and sessionid) from DevTools → Application → Cookies.",
                    )
                    .size(10.5)
                    .color(MUTED),
                );
                ui.add_space(8.0);
                ui.add(
                    egui::TextEdit::multiline(&mut self.cookie_text)
                        .desired_rows(5)
                        .desired_width(f32::INFINITY)
                        .font(egui::TextStyle::Monospace),
                );
                if let Some(error) = &self.cookie_error {
                    ui.label(RichText::new(error).size(10.5).color(RED));
                }
                ui.add_space(8.0);
                if ui.button("Use this session").clicked() {
                    use_cookie = true;
                }
            });

        if use_cookie {
            let value = self.cookie_text.clone();
            self.cookie_error = None;
            self.busy = true;
            let tx = self.tx.clone();
            let context = ctx.clone();
            std::thread::spawn(move || {
                let result = session::session_from_cookie(&value).map_err(|error| error.to_string());
                let _ = tx.send(Msg::CookieSession(result));
                context.request_repaint();
            });
        }
        if !open {
            self.cookie_open = false;
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain(ctx);
        self.header(ctx);
        self.footer(ctx);
        self.body(ctx);
    }
}

fn section(ui: &mut egui::Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .size(9.0)
            .strong()
            .color(MUTED),
    );
}

fn account_block(
    ui: &mut egui::Ui,
    title: &str,
    profile: Option<&Profile>,
    texture: Option<&TextureHandle>,
    empty: &str,
) {
    section(ui, title);
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::vec2(64.0, 64.0), egui::Sense::hover());
        if let Some(texture) = texture {
            ui.painter().image(
                texture.id(),
                rect,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            ui.painter()
                .circle_filled(rect.center(), 32.0, Color32::from_rgb(36, 39, 44));
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "?",
                egui::FontId::proportional(20.0),
                DIM,
            );
        }
        ui.add_space(10.0);
        ui.vertical(|ui| match profile {
            Some(profile) => {
                ui.label(RichText::new(&profile.name).size(14.0).strong().color(TEXT));
                steam_id_link(ui, &profile.steamid);
            }
            None => {
                ui.label(RichText::new(empty).size(13.0).color(MUTED));
                ui.label(RichText::new("—").monospace().size(10.0).color(DIM));
            }
        });
    });
}

fn source_id_line(ui: &mut egui::Ui, prefix: &str, steamid: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        ui.label(
            RichText::new(format!("{prefix} ("))
                .monospace()
                .size(10.5)
                .color(MUTED),
        );
        steam_id_link(ui, steamid);
        ui.label(RichText::new(")").monospace().size(10.5).color(MUTED));
    });
}

fn steam_id_link(ui: &mut egui::Ui, steamid: &str) -> egui::Response {
    let response = ui.add(
        egui::Label::new(
            RichText::new(steamid)
                .monospace()
                .size(10.5)
                .color(MUTED),
        )
        .sense(egui::Sense::click()),
    );
    if response.hovered() {
        let rect = response.rect;
        ui.painter().line_segment(
            [
                egui::pos2(rect.left(), rect.bottom() - 2.0),
                egui::pos2(rect.right(), rect.bottom() - 2.0),
            ],
            egui::Stroke::new(1.0, Color32::from_rgb(102, 192, 244)),
        );
    }
    if response.clicked() {
        open_profile_in_chrome(steamid);
    }
    if response.hovered() {
        response.on_hover_cursor(egui::CursorIcon::PointingHand)
    } else {
        response
    }
}

fn open_profile_in_chrome(steamid: &str) {
    let url = format!("https://steamcommunity.com/profiles/{steamid}");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        let mut candidates = vec![
            std::path::PathBuf::from(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            std::path::PathBuf::from(
                r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            ),
        ];
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            candidates.push(
                std::path::Path::new(&local).join(r"Google\Chrome\Application\chrome.exe"),
            );
        }
        if let Some(chrome) = candidates.into_iter().find(|path| path.exists()) {
            let _ = std::process::Command::new(chrome)
                .arg(&url)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            return;
        }
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", "chrome", &url])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
    }
}

fn spawn_texture(
    ctx: &egui::Context,
    tx: Sender<Msg>,
    which: Which,
    client: reqwest::blocking::Client,
    url: String,
) {
    if url.is_empty() {
        return;
    }
    let context = ctx.clone();
    std::thread::spawn(move || {
        if let Ok(bytes) = api::download_image(&client, &url) {
            let _ = tx.send(Msg::Texture(which, bytes));
            context.request_repaint();
        }
    });
}

fn avatar_texture(ctx: &egui::Context, name: &str, bytes: &[u8]) -> Option<TextureHandle> {
    let image = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = 144u32;
    let resized = image::imageops::resize(
        &image,
        size,
        size,
        image::imageops::FilterType::Lanczos3,
    );
    let mut rgba = resized.into_raw();
    let center = (size as f32 - 1.0) / 2.0;
    let radius = center;
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 - center;
            let dy = y as f32 - center;
            let distance = (dx * dx + dy * dy).sqrt();
            let alpha = if distance <= radius - 1.5 {
                1.0
            } else if distance >= radius {
                0.0
            } else {
                (radius - distance) / 1.5
            };
            let index = ((y * size + x) * 4 + 3) as usize;
            rgba[index] = (rgba[index] as f32 * alpha) as u8;
        }
    }
    let image = egui::ColorImage::from_rgba_unmultiplied([size as usize, size as usize], &rgba);
    Some(ctx.load_texture(name, image, egui::TextureOptions::LINEAR))
}

fn install_style(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    if let Ok(data) = std::fs::read(r"C:\Windows\Fonts\segoeui.ttf") {
        fonts.font_data.insert(
            "segoe".into(),
            egui::FontData::from_owned(data),
        );
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, "segoe".into());
        }
    }
    if let Ok(data) = std::fs::read(r"C:\Windows\Fonts\consola.ttf") {
        fonts.font_data.insert(
            "consola".into(),
            egui::FontData::from_owned(data),
        );
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            family.insert(0, "consola".into());
        }
    }
    ctx.set_fonts(fonts);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = FIELD;
    visuals.faint_bg_color = Color32::from_rgb(33, 36, 40);
    visuals.selection.bg_fill = Color32::from_rgb(54, 59, 66);
    visuals.selection.stroke = egui::Stroke::new(1.0, TEXT);
    visuals.widgets.noninteractive.bg_fill = PANEL;
    visuals.widgets.noninteractive.bg_stroke = egui::Stroke::new(1.0, LINE);
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(42, 45, 50);
    visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(35, 38, 42);
    visuals.widgets.inactive.bg_stroke = egui::Stroke::new(1.0, LINE);
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(51, 55, 61);
    visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(68, 73, 80));
    visuals.widgets.active.bg_fill = Color32::from_rgb(57, 61, 68);
    visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0, Color32::from_rgb(80, 86, 94));
    visuals.window_stroke = egui::Stroke::new(1.0, LINE);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = egui::vec2(8.0, 6.0);
    style.spacing.button_padding = egui::vec2(10.0, 5.0);
    style.spacing.interact_size.y = 24.0;
    style.text_styles.insert(
        egui::TextStyle::Body,
        egui::FontId::new(12.5, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        egui::FontId::new(12.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        egui::FontId::new(10.0, egui::FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        egui::FontId::new(11.0, egui::FontFamily::Monospace),
    );
    ctx.set_style(style);
}

