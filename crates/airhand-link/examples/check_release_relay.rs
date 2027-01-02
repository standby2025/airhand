//! Offline release preflight. Use the same parsers as a fresh desktop profile.
use airhand_link::net::{parse_fingerprint, relay_address};
use anyhow::{Context, Result, ensure};

fn check(server: &str, fingerprint: &str) -> Result<()> {
    ensure!(
        !server.contains(char::is_control),
        "AIRHAND_SERVER must be a single host:port"
    );
    relay_address(server).context("invalid AIRHAND_SERVER (expected host:port)")?;
    ensure!(
        fingerprint.len() <= 512
            && !fingerprint.contains(['\r', '\n'])
            && parse_fingerprint(fingerprint)
                .context("invalid AIRHAND_SERVER_FP")?
                .is_some(),
        "AIRHAND_SERVER_FP must be a single SHA-256 fingerprint (64 hex digits)"
    );
    Ok(())
}

fn main() -> Result<()> {
    check(
        &std::env::var("AIRHAND_SERVER").context("missing AIRHAND_SERVER")?,
        &std::env::var("AIRHAND_SERVER_FP").context("missing AIRHAND_SERVER_FP")?,
    )
}

#[cfg(test)]
mod tests {
    use super::check;

    #[test]
    fn release_requires_a_real_relay_namespace_and_pin() {
        let pin = "aB".repeat(32);
        for addr in [
            "",
            "lan",
            "relay.example.com",
            "https://host:4433",
            "host:0",
            "host:65536",
            "host:1\n",
        ] {
            assert!(check(addr, &pin).is_err());
        }
        for fp in ["", ":", "abc", &"x".repeat(64), &format!("{pin}\n")] {
            assert!(check("relay.example.com:4433", fp).is_err());
        }
        for addr in [
            "relay.example.com:4433",
            "127.0.0.1:4433",
            "[fd00::42]:4433",
        ] {
            check(addr, &pin).unwrap();
            check(addr, &["AB"; 32].join(":")).unwrap();
        }
    }
}
