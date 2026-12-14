//! VADIUM Host: an installed service creates its own random permanent password once and reports it to the
//! UNI portal (`<api>/host/register`), where a technician assigns the PC to a company.
//! Password-only access is switched on only after the portal has the password, so a PC that cannot
//! register stays reachable with the one-time password.

use base::config::keys;
use hbb_common::{
    config::Config,
    log,
    rand::{rngs::OsRng, RngCore as _},
    tokio::time::Instant,
};
use serde_json::json;
use std::{sync::Mutex, time::Duration};

const REGISTERED_OPTION: &str = "vadium-host-registered";
const RETRY: Duration = Duration::from_secs(300);
const REJECTED_RETRY: Duration = Duration::from_secs(6 * 3600);
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

lazy_static::lazy_static! {
    // (id, password) set locally but not yet confirmed by the portal.
    static ref PENDING: Mutex<Option<(String, String)>> = Mutex::new(None);
    static ref NEXT_TRY: Mutex<Option<Instant>> = Mutex::new(None);
}

pub async fn ensure_registered(heartbeat_url: &str) {
    if !(crate::platform::is_installed() && crate::is_server()) {
        return;
    }
    let id = Config::get_id();
    if id.is_empty() || Config::get_option(REGISTERED_OPTION) == id {
        return;
    }
    if matches!(*NEXT_TRY.lock().unwrap(), Some(at) if Instant::now() < at) {
        return;
    }
    let Some(password) = pending_password(&id) else {
        retry_after(REJECTED_RETRY);
        return;
    };
    let body = json!({
        "id": id,
        "uuid": crate::encode64(hbb_common::get_uuid()),
        "password": password,
        "hostname": crate::common::hostname(),
        "os": crate::get_sysinfo()["os"],
    });
    let url = heartbeat_url.replace("/api/heartbeat", "/host/register");
    match crate::post_request_with_status(url, body.to_string(), "").await {
        Ok((200, _)) => {
            Config::set_option(keys::OPTION_APPROVE_MODE.to_owned(), "password".to_owned());
            Config::set_option(
                keys::OPTION_VERIFICATION_METHOD.to_owned(),
                "use-permanent-password".to_owned(),
            );
            Config::set_option(REGISTERED_OPTION.to_owned(), id);
            *PENDING.lock().unwrap() = None;
            log::info!("VADIUM host registered in the portal");
        }
        Ok((status, _)) if (400..500).contains(&status) => {
            log::warn!("VADIUM host registration rejected: HTTP {status}");
            retry_after(REJECTED_RETRY);
        }
        Ok((status, _)) => {
            log::warn!("VADIUM host registration failed: HTTP {status}");
            retry_after(RETRY);
        }
        Err(e) => {
            log::warn!("VADIUM host registration failed: {e}");
            retry_after(RETRY);
        }
    }
}

fn pending_password(id: &str) -> Option<String> {
    let mut pending = PENDING.lock().unwrap();
    if let Some((pending_id, password)) = pending.as_ref() {
        if pending_id == id {
            return Some(password.clone());
        }
    }
    let password = random_password()?;
    if !Config::set_permanent_password(&password) {
        log::warn!("VADIUM host: permanent password cannot be set");
        return None;
    }
    *pending = Some((id.to_owned(), password.clone()));
    Some(password)
}

fn random_password() -> Option<String> {
    let mut bytes = [0u8; 24];
    if let Err(e) = OsRng.try_fill_bytes(&mut bytes) {
        log::warn!("VADIUM host: no random source: {e}");
        return None;
    }
    Some(bytes.iter().map(|b| ALPHABET[(*b & 63) as usize] as char).collect())
}

fn retry_after(delay: Duration) {
    *NEXT_TRY.lock().unwrap() = Some(Instant::now() + delay);
}
