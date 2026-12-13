//! Offline issuer utility. Only a TEST build contains signing code.

#[cfg(all(duduclaw_test_root, target_os = "linux"))]
mod disposable {
    use duduclaw_license::{License, LicenseTier, key::{TEST_ISSUER_ID, test_license_payload}};
    use ed25519_dalek::{Signer, SigningKey};
    use std::{
        fs::{File, OpenOptions},
        io::{Read, Write},
        os::unix::fs::{MetadataExt, OpenOptionsExt},
        path::Path,
    };

    const ISSUER: &str = "TEST-license-issuer.seed";
    const PUBLIC: &str = "TEST-license-issuer.pub";
    const HEADER: &[u8] = b"DUDUCLAW-TEST-ISSUER-SEED-v1\0";
    type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

    fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    }

    fn issue(dir: &Path, fingerprint: &str) -> Result<()> {
        let seed_file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(dir.join(ISSUER))?;
        let metadata = seed_file.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 || metadata.mode() & 0o7777 != 0o600 {
            return Err("unsafe TEST issuer file".into());
        }
        let mut bytes = Vec::new();
        seed_file.take((HEADER.len() + 33) as u64).read_to_end(&mut bytes)?;
        let seed = bytes.strip_prefix(HEADER).ok_or("invalid TEST issuer file")?.try_into()?;
        let secret = SigningKey::from_bytes(seed);
        if fingerprint.is_empty() || fingerprint.len() > 256
            || !fingerprint.bytes().all(|byte| byte.is_ascii_graphic())
        {
            return Err("invalid host fingerprint".into());
        }
        let mut license = License::new(
            "TEST-local-subscription",
            "TEST-local-customer",
            LicenseTier::SelfHostPro,
            fingerprint,
            chrono::Duration::days(2),
            TEST_ISSUER_ID,
        );
        license.signature = secret.sign(&test_license_payload(&license)?).to_bytes().to_vec();
        write_new(&dir.join("TEST-license.json"), &serde_json::to_vec_pretty(&license)?)
    }

    pub fn run() -> Result<()> {
        let args = std::env::args().skip(1).collect::<Vec<_>>();
        match args.as_slice() {
            [command, directory] if command == "keygen" => {
                let dir = Path::new(directory);
                let mut seed = [0; 32];
                File::open("/dev/urandom")?.read_exact(&mut seed)?;
                let secret = SigningKey::from_bytes(&seed);
                let mut private = HEADER.to_vec();
                private.extend(seed);
                write_new(&dir.join(ISSUER), &private)?;
                let public = format!("{}\n", hex::encode(secret.verifying_key().to_bytes()));
                write_new(&dir.join(PUBLIC), public.as_bytes())
            }
            [command, directory, fingerprint] if command == "issue" => issue(Path::new(directory), fingerprint),
            _ => Err("expected keygen DIRECTORY or issue DIRECTORY HOST_FINGERPRINT".into()),
        }
    }
}

fn main() {
    #[cfg(all(duduclaw_test_root, target_os = "linux"))]
    if disposable::run().is_ok() {
        return;
    }
    eprintln!("disposable TEST license operation refused");
    std::process::exit(1);
}
