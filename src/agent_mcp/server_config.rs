use hbb_common::config::{
    keys::{OPTION_API_SERVER, OPTION_CUSTOM_RENDEZVOUS_SERVER, OPTION_KEY, OPTION_RELAY_SERVER},
    Config2,
};

const SERVER_OPTIONS: [&str; 4] = [
    OPTION_CUSTOM_RENDEZVOUS_SERVER,
    OPTION_RELAY_SERVER,
    OPTION_API_SERVER,
    OPTION_KEY,
];

pub(crate) fn restore_missing(local: &Config2, mut service: Config2) -> Config2 {
    // After a failed sync the daemon can still have the device identity but lack
    // its servers. Never pair an existing endpoint with another profile's key.
    for key in SERVER_OPTIONS {
        if let Some(value) = service.options.get(key) {
            if value.is_empty() || local.options.get(key) != Some(value) {
                return service;
            }
        }
    }
    for key in SERVER_OPTIONS {
        if let Some(value) = local.options.get(key).filter(|v| !v.is_empty()) {
            service
                .options
                .entry(key.into())
                .or_insert_with(|| value.clone());
        }
    }
    service
}

#[cfg(any(windows, test))]
pub(crate) fn import_service_options(user: &std::path::Path, service: &std::path::Path) {
    use hbb_common::{config::store_path, get_modified_time, log};

    // A failed read must not be mistaken for an empty profile. Both files
    // contain on-disk values, including encrypted options unrelated to servers.
    let read = |path: &std::path::Path| {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| hbb_common::toml::from_str::<Config2>(&text).ok())
    };
    let (Some(user_config), Some(service_config)) = (read(user), read(service)) else {
        log::warn!("Skipping service options import: cannot read both configurations");
        return;
    };
    let updated = if get_modified_time(user) > get_modified_time(service) {
        restore_missing(&service_config, user_config)
    } else {
        restore_missing(&user_config, service_config.clone())
    };
    if updated != service_config {
        if let Err(err) = store_path(service.to_owned(), updated) {
            log::error!("Failed to import service options: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured() -> Config2 {
        let mut config = Config2::default();
        for (key, value) in SERVER_OPTIONS.into_iter().zip([
            "id.example.test",
            "relay.example.test:21117",
            "https://api.example.test",
            "example-key",
        ]) {
            config.options.insert(key.into(), value.into());
        }
        config
    }

    #[test]
    fn restores_only_the_network_dialog_after_an_unsynced_upgrade() {
        let mut local = configured();
        local.options.insert("stop-service".into(), "Y".into());
        let mut service = Config2::default();
        service.options.insert("enable-keyboard".into(), "N".into());
        let restored = restore_missing(&local, service.clone());
        let mut expected = configured();
        expected.options.extend(service.options);
        assert_eq!(restored, expected);
        assert_eq!(restore_missing(&local, restored), expected);
    }

    #[test]
    fn restores_a_missing_relay_for_the_same_servers() {
        let local = configured();
        let mut service = local.clone();
        service.options.remove(OPTION_RELAY_SERVER);
        assert_eq!(restore_missing(&local, service), local);
    }

    #[test]
    fn keeps_conflicting_or_explicitly_cleared_profiles_intact() {
        for key in SERVER_OPTIONS {
            for value in ["different", ""] {
                let mut service = Config2::default();
                service.options.insert(key.into(), value.into());
                assert_eq!(restore_missing(&configured(), service.clone()), service);
            }
        }
    }

    #[test]
    fn no_saved_servers_means_no_defaults_are_injected() {
        let empty = Config2::default();
        assert_eq!(restore_missing(&empty, empty.clone()), empty);
        assert_eq!(restore_missing(&empty, configured()), configured());
    }

    #[test]
    fn service_import_preserves_servers_in_either_file_and_the_newer_preferences() {
        use hbb_common::config::{load_path, store_path};
        use std::fs;

        let dir = std::env::temp_dir().join(format!("server-options-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let user = dir.join("user.toml");
        let service = dir.join("service.toml");
        for user_newer in [false, true] {
            let (older, newer) = if user_newer {
                (&service, &user)
            } else {
                (&user, &service)
            };
            let mut previous = configured();
            previous.options.insert("stop-service".into(), "Y".into());
            store_path(older.clone(), previous).unwrap();
            fs::File::options()
                .write(true)
                .open(older)
                .unwrap()
                .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(86400))
                .unwrap();
            let mut current = Config2::default();
            current.options.insert("enable-keyboard".into(), "N".into());
            store_path(newer.clone(), current.clone()).unwrap();
            let original = fs::read(&user).unwrap();
            import_service_options(&user, &service);
            current.options.extend(configured().options);
            assert_eq!(load_path::<Config2>(service.clone()), current);
            assert_eq!(fs::read(&user).unwrap(), original);
        }
        fs::write(&user, "[invalid").unwrap();
        let original = fs::read(&service).unwrap();
        import_service_options(&user, &service);
        assert_eq!(fs::read(&service).unwrap(), original);
        fs::remove_dir_all(dir).unwrap();
    }
}
