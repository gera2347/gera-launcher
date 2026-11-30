//! Optional, local-only server geolocation. DNS is resolved through the OS
//! configured resolver (including Minecraft SRV); GeoIP data never leaves the
//! machine. The database is downloaded only after an explicit user action.

use hickory_resolver::TokioAsyncResolver;
use maxminddb::{geoip2, Reader};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};
use tauri::Emitter;

const DBIP_DOWNLOAD: &str = "https://download.db-ip.com/free/dbip-city-lite";
const DB_NAME: &str = "dbip-city-lite.mmdb";
const MAX_ARCHIVE_SIZE: u64 = 250 * 1024 * 1024;
const CACHE_TTL_MS: u64 = 30 * 24 * 60 * 60 * 1000;
const NEGATIVE_CACHE_TTL_MS: u64 = 10 * 60 * 1000;

static DNS_RESOLVER: OnceLock<Result<TokioAsyncResolver, String>> = OnceLock::new();
static CACHE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn root() -> PathBuf {
    crate::paths::data_home().join("gera-launcher/geoip")
}

fn db_path() -> PathBuf {
    root().join(DB_NAME)
}

fn cache_path() -> PathBuf {
    root().join("servers-cache.json")
}

fn metadata_path() -> PathBuf {
    root().join("database-info.json")
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeoIpStatus {
    pub installed: bool,
    pub updated_at: Option<u64>,
    pub database_type: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerLocation {
    pub ip: String,
    pub city: Option<String>,
    pub country: Option<String>,
    pub country_code: Option<String>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
    pub approximate: bool,
    pub resolved_host: String,
    pub resolved_port: u16,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GeoIpProgress {
    pub downloaded: u64,
    pub total: u64,
    pub phase: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    cached_at: u64,
    location: Option<ServerLocation>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct GeoCache {
    #[serde(default)]
    entries: BTreeMap<String, CacheEntry>,
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn status() -> GeoIpStatus {
    let path = db_path();
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct StoredMetadata {
        database_type: String,
    }
    let Ok(text) = fs::read_to_string(metadata_path()) else {
        return GeoIpStatus {
            installed: false,
            updated_at: None,
            database_type: None,
        };
    };
    let Ok(stored) = serde_json::from_str::<StoredMetadata>(&text) else {
        return GeoIpStatus {
            installed: false,
            updated_at: None,
            database_type: None,
        };
    };
    GeoIpStatus {
        installed: path.is_file() && stored.database_type == "DBIP-City-Lite",
        updated_at: fs::metadata(path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() * 1000),
        database_type: Some(stored.database_type),
    }
}

fn emit_progress(app: &tauri::AppHandle, downloaded: u64, total: u64, phase: &str) {
    let _ = app.emit(
        "geoip-progress",
        GeoIpProgress {
            downloaded,
            total,
            phase: phase.to_string(),
        },
    );
}

/// Download the latest public DB-IP City Lite MMDB. It is updated monthly and
/// does not require an account or API key.
pub fn install(app: &tauri::AppHandle) -> Result<GeoIpStatus, String> {
    fs::create_dir_all(root()).map_err(|e| format!("Не удалось создать папку GeoIP: {e}"))?;
    emit_progress(app, 0, 0, "download");
    let (downloaded, archive) = download_dbip(app)?;
    if downloaded == 0 || downloaded > MAX_ARCHIVE_SIZE {
        let _ = fs::remove_file(&archive);
        return Err("Размер архива DB-IP City Lite выглядит некорректно.".into());
    }
    emit_progress(app, downloaded, downloaded, "verify");
    let temp_db = root().join("dbip-city-lite.mmdb.new");
    if let Err(error) = extract_database(&archive, &temp_db) {
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_file(&temp_db);
        return Err(error);
    }
    let reader = match Reader::open_readfile(&temp_db) {
        Ok(reader) => reader,
        Err(error) => {
            let _ = fs::remove_file(&archive);
            let _ = fs::remove_file(&temp_db);
            return Err(format!("Загруженная база DB-IP повреждена: {error}"));
        }
    };
    if reader.metadata().database_type != "DBIP-City-Lite" {
        let _ = fs::remove_file(&archive);
        let _ = fs::remove_file(&temp_db);
        return Err("DB-IP прислал неожиданный тип базы данных.".into());
    }
    let db_type = reader.metadata().database_type.to_string();
    drop(reader);
    let metadata_temp = root().join("database-info.json.new");
    let metadata_text = serde_json::to_vec(&serde_json::json!({ "databaseType": db_type }))
        .map_err(|e| format!("Не удалось записать данные версии DB-IP: {e}"))?;
    fs::write(&metadata_temp, metadata_text)
        .map_err(|e| format!("Не удалось записать дату DB-IP: {e}"))?;
    let installed_db = db_path();
    let previous_db = root().join("dbip-city-lite.mmdb.previous");
    let had_previous = installed_db.exists();
    if had_previous {
        let _ = fs::remove_file(&previous_db);
        fs::rename(&installed_db, &previous_db)
            .map_err(|e| format!("Не удалось подготовить обновление DB-IP: {e}"))?;
    }
    if let Err(error) = fs::rename(&temp_db, &installed_db) {
        let _ = fs::remove_file(&metadata_temp);
        if had_previous {
            let _ = fs::rename(&previous_db, &installed_db);
        }
        return Err(format!("Не удалось сохранить базу DB-IP: {error}"));
    }
    let metadata_file = metadata_path();
    let metadata_backup = root().join("database-info.json.previous");
    let had_metadata = metadata_file.exists();
    if had_metadata {
        let _ = fs::remove_file(&metadata_backup);
        if let Err(error) = fs::rename(&metadata_file, &metadata_backup) {
            let _ = fs::remove_file(&installed_db);
            if had_previous {
                let _ = fs::rename(&previous_db, &installed_db);
            }
            return Err(format!("Не удалось обновить метаданные DB-IP: {error}"));
        }
    }
    if let Err(error) = fs::rename(&metadata_temp, &metadata_file) {
        if had_metadata {
            let _ = fs::rename(&metadata_backup, &metadata_file);
        }
        let _ = fs::remove_file(&installed_db);
        if had_previous {
            let _ = fs::rename(&previous_db, &installed_db);
        }
        return Err(format!("Не удалось сохранить метаданные DB-IP: {error}"));
    }
    let _ = fs::remove_file(metadata_backup);
    let _ = fs::remove_file(previous_db);
    let _ = fs::remove_file(&archive);
    emit_progress(app, downloaded, downloaded, "done");
    Ok(status())
}

fn latest_dbip_archives() -> Vec<(i32, u32)> {
    // Convert Unix days to a Gregorian year/month (UTC), then try this month
    // and two previous releases in case DB-IP hasn't published this month's file yet.
    let days = (now_ms() / 86_400_000) as i64;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    let mut index = year * 12 + month - 1;
    let mut result = Vec::with_capacity(3);
    for _ in 0..3 {
        let y = index.div_euclid(12);
        let m = index.rem_euclid(12) + 1;
        result.push((y as i32, m as u32));
        index -= 1;
    }
    result
}

fn download_dbip(app: &tauri::AppHandle) -> Result<(u64, PathBuf), String> {
    let mut last_error = String::new();
    for (year, month) in latest_dbip_archives() {
        let file = format!("dbip-city-lite-{year}-{month:02}.mmdb.gz");
        let archive = root().join(&file);
        // Never mistake a leftover, previously downloaded archive for a fresh
        // update. A partial `.part` is still resumed by the shared downloader.
        let _ = fs::remove_file(&archive);
        let url = format!("{DBIP_DOWNLOAD}-{year}-{month:02}.mmdb.gz");
        match crate::net::download_to(&url, &archive, 0, None, &mut |done, total| {
            emit_progress(app, done, total, "download");
        }) {
            Ok(size) if size > 0 && size <= MAX_ARCHIVE_SIZE => return Ok((size, archive)),
            Ok(_) => last_error = "DB-IP вернул пустой файл или архив слишком велик.".into(),
            Err(error) => last_error = error,
        }
    }
    Err(format!("Не удалось скачать базу DB-IP City Lite: {last_error}"))
}

fn extract_database(archive: &Path, destination: &Path) -> Result<(), String> {
    let file = fs::File::open(archive).map_err(|e| format!("Не удалось открыть архив DB-IP: {e}"))?;
    let decoder = flate2::read::GzDecoder::new(file);
    let mut output = fs::File::create(destination)
        .map_err(|e| format!("Не удалось создать базу DB-IP City Lite: {e}"))?;
    let size = std::io::copy(&mut decoder.take(200 * 1024 * 1024 + 1), &mut output)
        .map_err(|e| format!("Архив DB-IP повреждён: {e}"))?;
    if size == 0 || size > 200 * 1024 * 1024 {
        return Err("Размер базы DB-IP City Lite вне допустимого диапазона.".into());
    }
    use std::io::Write;
    output
        .flush()
        .map_err(|e| format!("Не удалось завершить запись DB-IP: {e}"))?;
    Ok(())
}

fn cache_key(host: &str, port: u16) -> String {
    format!(
        "{}:{port}",
        host.trim()
            .trim_matches(['[', ']'])
            .trim_end_matches('.')
            .to_ascii_lowercase()
    )
}

fn load_cache() -> GeoCache {
    let _guard = CACHE_LOCK.get_or_init(|| Mutex::new(())).lock().ok();
    load_cache_unlocked()
}

fn load_cache_unlocked() -> GeoCache {
    fs::read_to_string(cache_path())
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_cache(cache: &GeoCache) {
    let Some(_guard) = CACHE_LOCK.get_or_init(|| Mutex::new(())).lock().ok() else {
        return;
    };
    let path = cache_path();
    let mut merged = load_cache_unlocked();
    for (key, entry) in &cache.entries {
        let should_replace = merged
            .entries
            .get(key)
            .map(|existing| existing.cached_at <= entry.cached_at)
            .unwrap_or(true);
        if should_replace {
            merged.entries.insert(key.clone(), entry.clone());
        }
    }
    let Ok(text) = serde_json::to_vec(&merged) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let temp = path.with_extension("json.tmp");
    if fs::write(&temp, text).is_ok() {
        let backup = path.with_extension("json.previous");
        let had_old = path.exists();
        if had_old {
            let _ = fs::remove_file(&backup);
            if fs::rename(&path, &backup).is_err() {
                let _ = fs::remove_file(temp);
                return;
            }
        }
        if fs::rename(&temp, &path).is_err() {
            let _ = fs::remove_file(&temp);
            if had_old {
                let _ = fs::rename(&backup, &path);
            }
        } else if had_old {
            let _ = fs::remove_file(backup);
        }
    }
}

/// Resolve an optional Minecraft SRV record and use the local DB-IP City Lite
/// database. Private/reserved IPs are deliberately never looked up.
pub async fn locate(host: String, port: u16, force: bool) -> Result<Option<ServerLocation>, String> {
    let host = host.trim().trim_matches(['[', ']']).trim_end_matches('.').to_string();
    if host.is_empty() || port == 0 {
        return Err("Адрес сервера некорректен.".into());
    }
    let key = cache_key(&host, port);
    let mut cache = load_cache();
    if !force {
        if let Some(entry) = cache.entries.get(&key) {
            let ttl = if entry.location.is_some() {
                CACHE_TTL_MS
            } else {
                NEGATIVE_CACHE_TTL_MS
            };
            if now_ms().saturating_sub(entry.cached_at) < ttl {
                return Ok(entry.location.clone());
            }
        }
    }
    if !status().installed {
        return Err("Для геолокации сначала установи DB-IP City Lite.".into());
    }

    let resolver = DNS_RESOLVER
        .get_or_init(|| TokioAsyncResolver::tokio_from_system_conf().map_err(|e| e.to_string()))
        .as_ref()
        .map_err(|e| format!("Не удалось открыть системный DNS: {e}"))?;
    let mut target = host.clone();
    let mut target_port = port;
    if host.parse::<IpAddr>().is_err() {
        let srv_name = format!("_minecraft._tcp.{host}.");
        if let Ok(records) = resolver.srv_lookup(srv_name).await {
            if let Some(srv) = records.iter().min_by_key(|record| record.priority()) {
                target = srv.target().to_utf8().trim_end_matches('.').to_string();
                target_port = srv.port();
            }
        }
    }
    let ips: Vec<IpAddr> = match target.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => resolver
            .lookup_ip(format!("{}.", target.trim_end_matches('.')))
            .await
            .map(|answer| answer.iter().collect())
            .unwrap_or_default(),
    };
    let public_ip = ips.into_iter().find(|ip| is_public_ip(*ip));
    let location = if let Some(ip) = public_ip {
        let target = target.clone();
        tauri::async_runtime::spawn_blocking(move || lookup_ip(ip, &target, target_port))
            .await
            .ok()
            .flatten()
    } else {
        None
    };
    cache.entries.insert(
        key,
        CacheEntry {
            cached_at: now_ms(),
            location: location.clone(),
        },
    );
    // Keep a bounded cache; a launcher should not grow this file forever.
    while cache.entries.len() > 2000 {
        if let Some(oldest) = cache
            .entries
            .iter()
            .min_by_key(|(_, entry)| entry.cached_at)
            .map(|(key, _)| key.clone())
        {
            cache.entries.remove(&oldest);
        } else {
            break;
        }
    }
    save_cache(&cache);
    Ok(location)
}

fn lookup_ip(ip: IpAddr, resolved_host: &str, resolved_port: u16) -> Option<ServerLocation> {
    static READER: OnceLock<RwLock<Option<(u128, Reader<Vec<u8>>)>> > = OnceLock::new();
    let stamp = fs::metadata(db_path())
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let cache = READER.get_or_init(|| RwLock::new(None));
    let mut cached = cache.write().ok()?;
    if cached.as_ref().map(|(cached_stamp, _)| *cached_stamp) != Some(stamp) {
        *cached = Some((stamp, Reader::open_readfile(db_path()).ok()?));
    }
    let reader = &cached.as_ref()?.1;
    let record = reader.lookup(ip).ok()?.decode::<geoip2::City>().ok()??;
    let city = record.city.names.russian.or(record.city.names.english).map(str::to_string);
    let country = record.country.names.russian.or(record.country.names.english).map(str::to_string);
    Some(ServerLocation {
        ip: ip.to_string(),
        city,
        country,
        country_code: record.country.iso_code.map(str::to_string),
        latitude: record.location.latitude,
        longitude: record.location.longitude,
        approximate: true,
        resolved_host: resolved_host.to_string(),
        resolved_port,
    })
}

fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => is_public_v4(ip),
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4() {
                return is_public_v4(mapped);
            }
            let octets = ip.octets();
            let unique_local = octets[0] & 0xfe == 0xfc; // fc00::/7
            let link_local = octets[0] == 0xfe && (octets[1] & 0xc0) == 0x80; // fe80::/10
            let documentation = octets[0] == 0x20 && octets[1] == 0x01 && octets[2] == 0x0d && octets[3] == 0xb8;
            let benchmarking = octets[0] == 0x20
                && octets[1] == 0x01
                && octets[2] == 0
                && octets[3] == 2
                && octets[4] == 0
                && octets[5] == 0;
            !ip.is_unspecified()
                && !ip.is_loopback()
                && !ip.is_multicast()
                && !unique_local
                && !link_local
                && !documentation
                && !benchmarking
                && !(octets[0] == 0x20
                    && octets[1] == 0x01
                    && octets[2] == 0
                    && ((octets[3] & 0xf0) == 0x10 || (octets[3] & 0xf0) == 0x20)) // ORCHID
                && !(octets[0] == 0xfe && (octets[1] & 0xc0) == 0xc0) // deprecated site-local
        }
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || ip == Ipv4Addr::BROADCAST
        || a == 0
        || a >= 240
        || (a == 100 && (64..=127).contains(&b)) // carrier-grade NAT
        || (a == 192 && b == 0 && c == 0)
        || (a == 192 && b == 0 && c == 2)
        || (a == 198 && (b == 18 || b == 19 || (b == 51 && c == 100)))
        || (a == 203 && b == 0 && c == 113))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_private_and_documentation_ranges() {
        for ip in [
            "10.0.0.1",
            "192.168.1.2",
            "127.0.0.1",
            "100.64.0.1",
            "203.0.113.8",
            "fc00::1",
            "fe80::1",
            "fec0::1",
            "2001:db8::1",
            "2001:10::1",
            "::ffff:192.168.1.2",
            "::192.168.1.2",
        ] {
            assert!(!is_public_ip(ip.parse().unwrap()), "{ip}");
        }
        assert!(is_public_ip("1.1.1.1".parse().unwrap()));
    }

    #[test]
    fn cache_key_normalizes_dns_name() {
        assert_eq!(cache_key(" Example.COM. ", 25565), "example.com:25565");
    }

}
