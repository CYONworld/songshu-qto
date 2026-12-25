fn main() {
    windows_reactor_setup::as_self_contained();
    let ico = std::path::Path::new("../../assets/app.ico");
    println!("cargo:rerun-if-changed=../../assets/app.ico");
    if ico.exists() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/app.ico");
        let _ = res.compile();
    }
}
