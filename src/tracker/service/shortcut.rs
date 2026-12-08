use super::*;

pub(super) fn reopen_shortcut_action_id() -> Vec<&'static str> {
    vec![
        "kwin",
        "applicationlauncher-reopen-latest",
        "KWin",
        "Reopen recently closed window",
    ]
}

pub(super) fn set_reopen_shortcut_active(active: bool) -> Result<(), String> {
    let connection = zbus::blocking::Connection::session().map_err(|err| err.to_string())?;
    let proxy = zbus::blocking::Proxy::new(
        &connection,
        KGLOBALACCEL_SERVICE,
        KGLOBALACCEL_PATH,
        KGLOBALACCEL_INTERFACE,
    )
    .map_err(|err| err.to_string())?;
    let action = reopen_shortcut_action_id();
    if active {
        // SetPresent with autoloading reactivates the configured key, even
        // when the user has reassigned or cleared the default binding.
        let keys: &[(Vec<i32>,)] = &[];
        let _: Vec<(Vec<i32>,)> = proxy
            .call("setShortcutKeys", &(action, keys, KGLOBALACCEL_SET_PRESENT))
            .map_err(|err| err.to_string())?;
    } else {
        proxy
            .call::<_, _, ()>("setInactive", &(action,))
            .map_err(|err| err.to_string())?;
    }
    Ok(())
}
