fn main() {
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=Cargo.toml");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("ProductName", "EduTools AirPlay Connector");
        res.set(
            "FileDescription",
            "Kabellose AirPlay-2-Verbindung für EduTools & Windows",
        );
        res.set("FileVersion", "1.0.1.0");
        res.set("ProductVersion", "1.0.1.0");
        res.set("OriginalFilename", "airplay-connector.exe");
        res.set("InternalName", "airplay-connector");
        res.compile().expect("failed to compile Windows resource");
    }
}
