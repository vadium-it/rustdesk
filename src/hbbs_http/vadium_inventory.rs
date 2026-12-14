// VADIUM Remote: read-only inventory for the UNI portal (volumes, physical disk health,
// disk errors in the System log, model and serial). Sent with sysinfo under the "vadium" key.
// Everything is read through Win32/WMI in-process; no external programs are started.

use hbb_common::{
    log,
    tokio::{self, time::Instant},
};
use serde_json::Value;
use std::{sync::Mutex, time::Duration};

const REFRESH: Duration = Duration::from_secs(3600);
const COLLECT_TIMEOUT: Duration = Duration::from_secs(60);

static LAST_COLLECTED: Mutex<Option<Instant>> = Mutex::new(None);

/// True once an hour, so the caller uploads sysinfo again with fresh disk usage.
pub fn refresh_due() -> bool {
    LAST_COLLECTED
        .lock()
        .unwrap()
        .map(|t| t.elapsed() >= REFRESH)
        .unwrap_or(false)
}

pub async fn collect() -> Option<Value> {
    *LAST_COLLECTED.lock().unwrap() = Some(Instant::now());
    match tokio::time::timeout(COLLECT_TIMEOUT, tokio::task::spawn_blocking(collect_blocking)).await {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => {
            log::warn!("vadium inventory task failed: {e}");
            None
        }
        Err(_) => {
            log::warn!("vadium inventory timed out");
            None
        }
    }
}

#[cfg(not(windows))]
fn collect_blocking() -> Option<Value> {
    None
}

#[cfg(windows)]
fn collect_blocking() -> Option<Value> {
    let mut out = serde_json::Map::new();
    out.insert("v".into(), serde_json::json!(1));
    out.insert("disks".into(), Value::Array(win::volumes()));
    out.insert("boot_time".into(), serde_json::json!(win::boot_time()));
    match win::wmi_inventory() {
        Ok(wmi) => out.extend(wmi),
        Err(e) => log::warn!("vadium inventory WMI failed: {e}"),
    }
    Some(Value::Object(out))
}

#[cfg(windows)]
mod win {
    use serde_json::{json, Map, Value};
    use windows::{
        core::{BSTR, HSTRING},
        Win32::{
            Storage::FileSystem::{
                GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW, GetVolumeInformationW,
            },
            System::{
                Com::{
                    CoCreateInstance, CoInitializeEx, CoInitializeSecurity, CoUninitialize,
                    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, EOAC_NONE, RPC_C_AUTHN_LEVEL_DEFAULT,
                    RPC_C_IMP_LEVEL_IMPERSONATE,
                },
                SystemInformation::GetTickCount64,
                Variant::{VARIANT, VT_BSTR},
                Wmi::{
                    IWbemClassObject, IWbemLocator, IWbemServices, WbemLocator,
                    WBEM_FLAG_FORWARD_ONLY, WBEM_FLAG_RETURN_IMMEDIATELY, WBEM_INFINITE,
                },
            },
        },
    };

    const DRIVE_REMOVABLE: u32 = 2;
    const DRIVE_FIXED: u32 = 3;
    const MB: u64 = 1024 * 1024;
    // Event sources whose warnings and errors mean trouble with a disk or file system.
    const DISK_SOURCES: &[&str] = &["disk", "Ntfs", "volmgr", "storahci", "stornvme", "iaStorA", "iaStorAVC", "nvme"];

    pub fn volumes() -> Vec<Value> {
        let mut buf = [0u16; 512];
        let len = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) } as usize;
        if len == 0 || len > buf.len() {
            return vec![];
        }
        buf[..len]
            .split(|c| *c == 0)
            .filter(|root| !root.is_empty())
            .filter_map(|root| volume(&String::from_utf16_lossy(root)))
            .collect()
    }

    fn volume(root: &str) -> Option<Value> {
        let path = HSTRING::from(root);
        let kind = unsafe { GetDriveTypeW(&path) };
        if kind != DRIVE_FIXED && kind != DRIVE_REMOVABLE {
            return None;
        }
        let (mut free, mut total) = (0u64, 0u64);
        unsafe { GetDiskFreeSpaceExW(&path, None, Some(&mut total), Some(&mut free)) }.ok()?;
        if total == 0 {
            return None;
        }
        let mut fs = [0u16; 32];
        let fs = match unsafe { GetVolumeInformationW(&path, None, None, None, None, Some(&mut fs)) } {
            Ok(()) => String::from_utf16_lossy(&fs[..fs.iter().position(|c| *c == 0).unwrap_or(fs.len())]),
            Err(_) => String::new(),
        };
        // Rounded to whole MB so that sysinfo is not re-sent for every byte written.
        Some(json!({
            "mount": root.trim_end_matches('\\'),
            "fs": fs,
            "total": total / MB * MB,
            "free": free / MB * MB,
            "removable": kind == DRIVE_REMOVABLE,
        }))
    }

    pub fn boot_time() -> u64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default();
        // Rounded to minutes; GetTickCount64 drifts by a few seconds between calls.
        (now.saturating_sub(unsafe { GetTickCount64() } / 1000) / 60) * 60
    }

    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    pub fn wmi_inventory() -> windows::core::Result<Map<String, Value>> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        let _com = Com;
        // Fails with RPC_E_TOO_LATE when the process already set COM security; that is fine.
        let _ = unsafe {
            CoInitializeSecurity(
                None,
                -1,
                None,
                None,
                RPC_C_AUTHN_LEVEL_DEFAULT,
                RPC_C_IMP_LEVEL_IMPERSONATE,
                None,
                EOAC_NONE,
                None,
            )
        };
        let locator: IWbemLocator = unsafe { CoCreateInstance(&WbemLocator, None, CLSCTX_INPROC_SERVER) }?;
        let cimv2 = connect(&locator, "root\\cimv2")?;
        let mut out = Map::new();

        if let Some(cs) = query(&cimv2, "SELECT Manufacturer, Model FROM Win32_ComputerSystem").into_iter().next() {
            put(&mut out, "manufacturer", text(&cs, "Manufacturer"));
            put(&mut out, "model", text(&cs, "Model"));
        }
        if let Some(bios) = query(&cimv2, "SELECT SerialNumber, SMBIOSBIOSVersion FROM Win32_BIOS").into_iter().next() {
            put(&mut out, "serial", text(&bios, "SerialNumber"));
            put(&mut out, "bios", text(&bios, "SMBIOSBIOSVersion"));
        }
        put(&mut out, "arch", arch(&cimv2));
        out.insert("disk_errors_7d".into(), json!(disk_errors(&cimv2)));

        if let Ok(storage) = connect(&locator, "root\\Microsoft\\Windows\\Storage") {
            let physical = physical_disks(&storage);
            if !physical.is_empty() {
                out.insert("physical".into(), Value::Array(physical));
            }
        }
        Ok(out)
    }

    fn connect(locator: &IWbemLocator, namespace: &str) -> windows::core::Result<IWbemServices> {
        unsafe {
            locator.ConnectServer(
                &BSTR::from(namespace),
                &BSTR::new(),
                &BSTR::new(),
                &BSTR::new(),
                0,
                &BSTR::new(),
                None,
            )
        }
    }

    fn query(server: &IWbemServices, wql: &str) -> Vec<IWbemClassObject> {
        let mut rows = vec![];
        let Ok(result) = (unsafe {
            server.ExecQuery(
                &BSTR::from("WQL"),
                &BSTR::from(wql),
                WBEM_FLAG_FORWARD_ONLY | WBEM_FLAG_RETURN_IMMEDIATELY,
                None,
            )
        }) else {
            return rows;
        };
        loop {
            let mut row: [Option<IWbemClassObject>; 1] = [None];
            let mut returned = 0;
            if unsafe { result.Next(WBEM_INFINITE, &mut row, &mut returned) }.is_err() || returned == 0 {
                break;
            }
            match row[0].take() {
                Some(r) => rows.push(r),
                None => break,
            }
        }
        rows
    }

    fn get(row: &IWbemClassObject, name: &str) -> Option<VARIANT> {
        let mut value = VARIANT::default();
        unsafe { row.Get(&HSTRING::from(name), 0, &mut value, None, None) }.ok()?;
        Some(value)
    }

    fn bstr(v: &VARIANT) -> Option<String> {
        if v.vt() != VT_BSTR {
            return None;
        }
        Some(unsafe { v.Anonymous.Anonymous.Anonymous.bstrVal.to_string() })
    }

    fn text(row: &IWbemClassObject, name: &str) -> Option<String> {
        let s = bstr(&get(row, name)?)?;
        let s = s.trim();
        (!s.is_empty()).then(|| s.to_owned())
    }

    // WMI returns uint64 properties as strings, smaller integers as numbers.
    fn number(row: &IWbemClassObject, name: &str) -> Option<i64> {
        let v = get(row, name)?;
        i64::try_from(&v)
            .ok()
            .or_else(|| bstr(&v)?.trim().parse().ok())
    }

    // The x64 build also runs emulated on Windows on ARM, so the build target alone cannot tell ARM64 apart.
    fn arch(cimv2: &IWbemServices) -> Option<String> {
        let cpu = query(cimv2, "SELECT Architecture FROM Win32_Processor").into_iter().next();
        if cpu.and_then(|c| number(&c, "Architecture")) == Some(12) {
            return Some("aarch64".to_owned());
        }
        Some(std::env::consts::ARCH.to_owned())
    }

    fn put(out: &mut Map<String, Value>, key: &str, value: Option<String>) {
        if let Some(v) = value {
            out.insert(key.into(), json!(v));
        }
    }

    fn disk_errors(cimv2: &IWbemServices) -> usize {
        let since = (hbb_common::chrono::Utc::now() - hbb_common::chrono::Duration::days(7))
            .format("%Y%m%d%H%M%S.000000+000")
            .to_string();
        let sources = DISK_SOURCES
            .iter()
            .map(|s| format!("SourceName = '{s}'"))
            .collect::<Vec<_>>()
            .join(" OR ");
        query(
            cimv2,
            &format!(
                "SELECT RecordNumber FROM Win32_NTLogEvent WHERE Logfile = 'System' AND EventType <= 2 AND TimeGenerated >= '{since}' AND ({sources})"
            ),
        )
        .len()
    }

    fn physical_disks(storage: &IWbemServices) -> Vec<Value> {
        let counters = query(storage, "SELECT DeviceId, Temperature, Wear FROM MSFT_StorageReliabilityCounter");
        query(storage, "SELECT DeviceId, FriendlyName, MediaType, Size, HealthStatus FROM MSFT_PhysicalDisk")
            .iter()
            .map(|d| {
                let mut out = Map::new();
                put(&mut out, "name", text(d, "FriendlyName"));
                let media = match number(d, "MediaType") {
                    Some(3) => Some("HDD"),
                    Some(4) => Some("SSD"),
                    Some(5) => Some("SCM"),
                    _ => None,
                };
                put(&mut out, "media", media.map(str::to_owned));
                if let Some(size) = number(d, "Size").filter(|s| *s > 0) {
                    out.insert("size".into(), json!(size));
                }
                let health = match number(d, "HealthStatus") {
                    Some(0) => Some("Healthy"),
                    Some(1) => Some("Warning"),
                    Some(2) => Some("Unhealthy"),
                    _ => None,
                };
                put(&mut out, "health", health.map(str::to_owned));
                let id = text(d, "DeviceId");
                if let Some(c) = counters.iter().find(|c| id.is_some() && text(c, "DeviceId") == id) {
                    if let Some(t) = number(c, "Temperature").filter(|t| *t > 0) {
                        out.insert("temp".into(), json!(t));
                    }
                    if let Some(w) = number(c, "Wear").filter(|w| (0..=100).contains(w)) {
                        out.insert("wear".into(), json!(w));
                    }
                }
                Value::Object(out)
            })
            .collect()
    }
}
