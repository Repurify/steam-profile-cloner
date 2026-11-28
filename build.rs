fn main() {
    #[cfg(windows)]
    {
        let mut res = winres::WindowsResource::new();
        res.set_icon("assets/steam.ico");
        if let Err(error) = res.compile() {
            println!("cargo:warning=icon resource failed: {error}");
        }
    }
}
