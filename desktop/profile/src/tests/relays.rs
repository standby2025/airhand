use super::*;

#[test]
fn seed_is_an_ordinary_entry_and_deleting_the_last_relay_survives_restart() {
    let dir = TempDir::new().unwrap();
    let mut p = open(&dir);
    let seed = Relay::new("", DEFAULT_SERVER, DEFAULT_SERVER_FP).unwrap();
    assert_eq!(p.relays, std::slice::from_ref(&seed));
    assert_eq!(p.server, seed.server);
    assert_eq!(p.fingerprint, seed.fingerprint);
    let home = Relay::new("Home", "relay:4433", &"ac".repeat(32)).unwrap();
    p.edit_relay(Some(&seed), Some(home.clone())).unwrap();
    assert_eq!(p.relays, std::slice::from_ref(&home));
    assert_eq!(p.server, home.server);
    assert_eq!(p.fingerprint, home.fingerprint);
    p.save_devices(vec![device("123456")]).unwrap();
    p.edit_relay(Some(&home), None).unwrap();
    let mut reopened = open(&dir);
    for empty in [&p, &reopened] {
        assert!(empty.relays.is_empty());
        assert!(empty.relay_settings().unwrap().is_empty());
        assert!(empty.server.is_empty() && empty.fingerprint.is_empty());
        assert!(empty.remembered().unwrap().is_none());
        assert!(empty.link().is_err());
        assert!(empty.link_for(&home.server).is_err());
        assert_eq!(empty.devices, [device("123456")]);
    }
    assert_eq!(reopened.identity.public(), p.identity.public());
    assert!(reopened.use_relay(&home.server).is_err());
    let restored = Relay::new("", "RELAY:04433", "").unwrap();
    reopened.edit_relay(None, Some(restored.clone())).unwrap();
    assert_eq!(reopened.server, restored.server);
    assert!(reopened.fingerprint.is_empty());
    assert_eq!(tofu(&reopened).load(&home.server), Some([0xac; 32]));
    assert_eq!(
        reopened.relay_settings().unwrap(),
        [(restored, Some(home.fingerprint))]
    );
}

#[test]
fn editing_in_place_tracks_only_the_selected_address_and_never_moves_trust() {
    let dir = TempDir::new().unwrap();
    let mut p = open(&dir);
    let seed = p.relays[0].clone();
    let first = Relay::new("Office", "office:1", &"55".repeat(32)).unwrap();
    let second = Relay::new("Home", "home:2", "").unwrap();
    p.edit_relay(Some(&seed), Some(first.clone())).unwrap();
    p.edit_relay(None, Some(second.clone())).unwrap();
    tofu(&p).try_save(&second.server, [0xb1; 32]).unwrap();
    let renamed = Relay::new("Desk", "office:1", "").unwrap();
    p.edit_relay(Some(&first), Some(renamed.clone())).unwrap();
    assert_eq!(p.server, second.server);
    assert_eq!(p.remembered().unwrap(), Some("b1".repeat(32)));
    let moved = Relay::new("Home", "other:2", "").unwrap();
    p.edit_relay(Some(&second), Some(moved.clone())).unwrap();
    assert_eq!(p.relays, [renamed.clone(), moved.clone()]);
    assert_eq!(open(&dir).server, moved.server);
    assert_eq!(p.remembered().unwrap(), None);
    assert_eq!(tofu(&p).load(&second.server), Some([0xb1; 32]));
    assert!(p.link_for(&second.server).is_err());
    p.use_relay(&renamed.server).unwrap();
    p.edit_relay(Some(&moved), None).unwrap();
    assert_eq!(p.server, renamed.server);
    assert_eq!(p.remembered().unwrap(), Some(first.fingerprint));
}

#[test]
fn invalid_duplicate_and_stale_edits_are_atomic_even_with_a_new_pin() {
    let dir = TempDir::new().unwrap();
    let mut p = open(&dir);
    let office = Relay::new(" Office ", " OFFICE.Example.:04433 ", &["AB"; 32].join(":")).unwrap();
    assert_eq!(office.name, "Office");
    assert_eq!(office.server, "office.example:4433");
    assert_eq!(office.fingerprint, "ab".repeat(32));
    p.edit_relay(None, Some(office.clone())).unwrap();
    let ipv6 = Relay::new("Home", "[2001:db8::1]:40", "").unwrap();
    p.edit_relay(None, Some(ipv6.clone())).unwrap();
    let file = dir.path().join("controller/profile.dat");
    let bytes = fs::read(&file).unwrap();
    let before = p.clone();
    p.use_relay(&ipv6.server).unwrap(); // A no-op must not rewrite the file.
    let mut invalid = office.clone();
    invalid.name = "bad\nname".into();
    assert!(p.edit_relay(None, None).is_err());
    assert!(p.edit_relay(Some(&invalid), None).is_err());
    assert!(p.edit_relay(Some(&office), Some(invalid)).is_err());
    assert!(Relay::new(&"名".repeat(61), "office:1", "").is_err());
    for alias in ["OFFICE.EXAMPLE:04433", " [2001:DB8:0:0:0:0:0:1]:040 "] {
        let collision = Relay {
            name: "Duplicate".into(),
            server: alias.into(),
            fingerprint: "fe".repeat(32),
        };
        assert!(p.edit_relay(None, Some(collision.clone())).is_err());
        let other = if address(alias).unwrap() == office.server {
            &ipv6
        } else {
            &office
        };
        assert!(p.edit_relay(Some(other), Some(collision)).is_err());
    }
    assert!(p.use_relay("missing:2").is_err());
    assert_eq!(p.relays, before.relays);
    assert_eq!(p.server, before.server);
    assert_eq!(p.fingerprint, before.fingerprint);
    assert_eq!(p.relay_revision, before.relay_revision);
    assert_eq!(fs::read(&file).unwrap(), bytes);
    assert_eq!(p.store.expected(&office.server).unwrap(), Some([0xab; 32]));
    assert_eq!(p.store.expected(&ipv6.server).unwrap(), None);
}

#[test]
fn revision_exhaustion_cannot_partially_publish_a_switch_or_pin_change() {
    let dir = TempDir::new().unwrap();
    let mut p = open(&dir);
    let seed = p.relays[0].clone();
    p.set_server("home:2", &"11".repeat(32)).unwrap();
    p.store
        .edit(|state| {
            state.relay_revision = u64::MAX;
            Ok(())
        })
        .unwrap();
    p.refresh().unwrap();
    assert!(p.use_relay(&seed.server).is_err());
    assert!(p.set_server("home:2", &"22".repeat(32)).is_err());
    for unchanged in [p, open(&dir)] {
        assert_eq!(unchanged.relay_revision, u64::MAX);
        assert_eq!(unchanged.server, "home:2");
        assert_eq!(unchanged.fingerprint, "11".repeat(32));
        assert_eq!(
            unchanged.store.expected("home:2").unwrap(),
            Some([0x11; 32])
        );
    }
}

#[test]
fn list_limit_includes_the_seed_and_upserts_preserve_names_and_order() {
    let dir = TempDir::new().unwrap();
    let mut p = open(&dir);
    assert_eq!(MAX_RELAYS, 16);
    for i in 1..MAX_RELAYS {
        let relay = Relay::new("Desk", &format!("desk:{i}"), "").unwrap();
        p.edit_relay(None, Some(relay)).unwrap();
    }
    let mut expected = p.relays.clone();
    let excess = Relay::new("", "excess:1", &"ca".repeat(32)).unwrap();
    assert!(p.edit_relay(None, Some(excess.clone())).is_err());
    assert_eq!(p.store.expected(&excess.server).unwrap(), None);
    assert_eq!(p.relays, expected);
    expected[1].fingerprint = "ee".repeat(32);
    p.set_server(" DESK:01 ", &expected[1].fingerprint).unwrap();
    assert_eq!(p.server, expected[1].server);
    assert_eq!(p.fingerprint, expected[1].fingerprint);
    assert_eq!(open(&dir).relays, expected);
}

#[test]
fn links_require_configured_addresses_and_take_pins_only_from_trusted_state() {
    let dir = TempDir::new().unwrap();
    let mut p = open(&dir);
    p.set_server("office:1", &"11".repeat(32)).unwrap();
    p.set_server("home:2", "").unwrap();
    let bogus = Relay::new("", "unknown:3", &"ff".repeat(32)).unwrap();
    p.relays.push(bogus.clone());
    assert!(p.link_for(&bogus.server).is_err());
    p.relays
        .iter_mut()
        .find(|r| r.server == "office:1")
        .unwrap()
        .fingerprint = bogus.fingerprint.clone();
    let link = p.link_for("office:1").unwrap();
    assert!(matches!(link.trust, Trust::Pinned(fp) if fp == [0x11; 32]));
    p.fingerprint = bogus.fingerprint.clone();
    assert!(p.link().is_err());
    assert_eq!(p.store.expected("home:2").unwrap(), None);
    p.server = bogus.server;
    assert!(p.link().is_err());
    assert_eq!(p.store.expected(&p.server).unwrap(), None);
}

#[test]
fn launch_overrides_use_their_own_address_and_never_replace_saved_pins() {
    let dir = TempDir::new().unwrap();
    let mut saved = open(&dir);
    saved.set_server("office:1", &"11".repeat(32)).unwrap();
    saved.set_server("home:2", &"22".repeat(32)).unwrap();
    let launch = |server, fingerprint| {
        Profile::open(
            dir.path().join("controller"),
            LoadOptions {
                server_override: Some(server),
                fingerprint_override: fingerprint,
            },
        )
        .unwrap()
    };
    let office = launch("OFFICE:01", None);
    assert_eq!(office.fingerprint, "11".repeat(32));
    let pin = "33".repeat(32);
    for address in ["office:1", "temporary:3"] {
        let mut p = launch(address, Some(&pin));
        assert_eq!(p.relays, saved.relays);
        let link = p.link_for(address).unwrap();
        assert!(matches!(link.trust, Trust::Pinned(fp) if fp == [0x33; 32]));
        let home = p.link_for("home:2").unwrap();
        assert!(matches!(home.trust, Trust::Pinned(fp) if fp == [0x22; 32]));
        assert_eq!(p.server, address);
        assert_eq!(p.fingerprint, pin);
        assert_eq!(open(&dir).server, "home:2");
        assert_eq!(p.store.expected("office:1").unwrap(), Some([0x11; 32]));
        assert_eq!(p.store.expected("temporary:3").unwrap(), None);
        p.use_relay("home:2").unwrap();
        assert!(p.link_for("temporary:3").is_err());
        assert_eq!(p.fingerprint, "22".repeat(32));
    }
}
