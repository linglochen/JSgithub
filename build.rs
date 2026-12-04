// 岚乔 UI 标准 · Rust build.rs
// 编译 ui/window.slint + 嵌入岚乔蓝全尺寸 ICO 与 Windows 版本详细信息
use std::env;

const APP_NAME: &str = "JSgithub";
const APP_FILE: &str = "JSgithub.exe";
const YEAR: u16 = 2026;

fn main() {
    println!("cargo:rerun-if-changed=ui/window.slint");
    println!("cargo:rerun-if-changed=assets/lanqiao.ico");

    slint_build::compile("ui/window.slint").expect("编译 ui/window.slint 失败");

    if env::var("CARGO_CFG_TARGET_OS").unwrap_or_default() != "windows" {
        return;
    }

    let icon = env::var("LANQIAO_ICON").unwrap_or_else(|_| "assets/lanqiao.ico".into());
    let v = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.1.0".into());
    let four = match v.split('.').collect::<Vec<_>>()[..] {
        [a] => format!("{a}.0.0.0"),
        [a, b] => format!("{a}.{b}.0.0"),
        [a, b, c] => format!("{a}.{b}.{c}.0"),
        [a, b, c, d, ..] => format!("{a}.{b}.{c}.{d}"),
        _ => "1.1.0.0".into(),
    };

    let mut res = winresource::WindowsResource::new();
    res.set_icon(&icon);
    res.set("FileDescription", APP_NAME);
    res.set("ProductName", APP_NAME);
    res.set("CompanyName", "岚乔");
    res.set(
        "LegalCopyright",
        &format!("Copyright © {YEAR} 岚乔. All rights reserved."),
    );
    res.set("LegalTrademarks", "岚乔");
    res.set("OriginalFilename", APP_FILE);
    res.set("FileVersion", &four);
    res.set("ProductVersion", &four);
    res.set_language(0x0804);
    res.compile().expect("嵌入 Windows 图标与版本资源失败");
}
