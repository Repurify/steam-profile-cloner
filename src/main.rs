#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod api;
mod app;
mod session;
mod win;

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(position) = args.iter().position(|arg| arg == "--check") {
        #[cfg(windows)]
        attach_console();
        let code = run_check(&args[position + 1..]);
        std::process::exit(code);
    }

    if args.iter().any(|arg| arg == "--random-url") {
        #[cfg(windows)]
        attach_console();
        std::process::exit(run_random_url());
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1000.0, 820.0])
            .with_min_inner_size([900.0, 720.0])
            .with_title("Steam Profile Cloner")
            .with_icon(steam_icon()),
        ..Default::default()
    };

    eframe::run_native(
        "Steam Profile Cloner",
        options,
        Box::new(|context| Ok(Box::new(app::App::new(context)))),
    )
}

fn steam_icon() -> egui::IconData {
    let bytes = include_bytes!("../assets/steam_logo.png");
    if let Ok(image) = image::load_from_memory(bytes) {
        let image = image.to_rgba8();
        let size = 256u32;
        let resized = image::imageops::resize(
            &image,
            size,
            size,
            image::imageops::FilterType::Lanczos3,
        );
        egui::IconData {
            rgba: resized.into_raw(),
            width: size,
            height: size,
        }
    } else {
        egui::IconData {
            rgba: vec![0, 0, 0, 0],
            width: 1,
            height: 1,
        }
    }
}

#[cfg(windows)]
fn attach_console() {
    extern "system" {
        fn AttachConsole(process_id: u32) -> i32;
    }
    unsafe {
        AttachConsole(0xFFFF_FFFF);
    }
}

fn run_random_url() -> i32 {
    let session = match session::discover_session() {
        Ok(session) => session,
        Err(error) => {
            println!("SESSION FAILED\n{error}");
            return 1;
        }
    };
    match api::random_custom_url(&session.client, "") {
        Ok(url) => {
            println!("RANDOM URL OK  {url}");
            0
        }
        Err(error) => {
            println!("RANDOM URL FAILED  {error}");
            1
        }
    }
}

fn run_check(inputs: &[String]) -> i32 {
    println!("Steam Profile Cloner — session check");
    let session = match session::discover_session() {
        Ok(session) => session,
        Err(error) => {
            println!("SESSION FAILED\n{error}");
            return 1;
        }
    };
    println!(
        "SESSION OK  {}  {}  [{}]",
        session.steamid, session.name, session.source
    );
    println!(
        "ACTIVE USER  {}",
        win::active_user()
            .map(|id| id.to_string())
            .unwrap_or_else(|| "unknown".into())
    );
    println!("AVATAR URL  {}", session.avatar);
    match api::download_image(&session.client, &session.avatar) {
        Ok(bytes) => println!("AVATAR OK  {} bytes", bytes.len()),
        Err(error) => println!("AVATAR FAILED  {error}"),
    }

    let mut code = 0;
    for input in inputs {
        if input.starts_with("--") {
            continue;
        }
        match api::fetch_profile(&session.client, input) {
            Ok(profile) => println!(
                "TARGET OK  {}  {}  {}",
                profile.steamid, profile.name, profile.avatar
            ),
            Err(error) => {
                println!("TARGET FAILED  {input}: {error}");
                code = 1;
            }
        }
    }
    code
}
