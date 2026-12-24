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
}
