//! HKCU Run 开机启动项（绝对路径，关闭即删，无文件残留）

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "JSgithub";

fn current_command() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("获取程序路径失败：{e}"))?;
    Ok(format!("\"{}\"", exe.to_string_lossy()))
}

/// 写入或删除当前用户的开机启动项。值始终指向当前 exe 的绝对路径。
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey(RUN_KEY)
        .map_err(|e| format!("打开开机启动注册表失败：{e}"))?;
    if enabled {
        let command = current_command()?;
        key.set_value(VALUE_NAME, &command)
            .map_err(|e| format!("写入开机启动项失败：{e}"))?;
    } else {
        match key.delete_value(VALUE_NAME) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("删除开机启动项失败：{e}")),
        }
    }
    Ok(())
}

pub fn is_enabled() -> bool {
    registered_command().is_some()
}

pub fn registered_command() -> Option<String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let key = hkcu.open_subkey(RUN_KEY).ok()?;
    key.get_value::<String, _>(VALUE_NAME).ok()
}

/// 配置为开启时，校正为当前 exe 的绝对路径；配置关闭时清理旧值。
pub fn reconcile(enabled: bool) -> Result<(), String> {
    if enabled {
        let expected = current_command()?;
        if registered_command().as_deref() != Some(expected.as_str()) {
            set_enabled(true)?;
        }
    } else if is_enabled() {
        set_enabled(false)?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_is_quoted_absolute_path() {
        let cmd = current_command().expect("current exe");
        assert!(cmd.starts_with('"'));
        assert!(cmd.ends_with('"'));
        assert!(cmd.contains("JSgithub") || cmd.contains("jsgithub"));
    }
}
