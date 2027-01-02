fn main() {
    windows_reactor_setup::as_self_contained();
    // Win10 22H2 启动修复：windows-reactor 静态引用 Win11 的
    // TryCreatePackageDependency / AddPackageDependency
    // （api-ms-win-appmodel-runtime-l1-1-5.dll），Win10 无此接口，
    // 普通导入表会在进 main 前被系统拦下（无法定位程序输入点）。
    // 对该 DLL 延迟加载，启动不再解析这两个符号；自包含运行时
    // 仍随包部署到 exe 同目录。
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:api-ms-win-appmodel-runtime-l1-1-5.dll");
    }
    let ico = std::path::Path::new("../../assets/app.ico");
    println!("cargo:rerun-if-changed=../../assets/app.ico");
    if ico.exists() {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/app.ico");
        let _ = res.compile();
    }
}
