fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "EduTools Windows-Assistent");
        res.set(
            "FileDescription",
            "EduTools Windows-Assistent (Beamer-Steuerung, AirPlay 2 & Office-Helfer)",
        );
        res.set("FileVersion", "2.0.0.0");
        res.set("ProductVersion", "2.0.0.0");
        res.set("OriginalFilename", "airplay-connector.exe");
        res.set("InternalName", "edutools-assistant");
        res.compile().expect("failed to compile Windows resource");
    }
}
