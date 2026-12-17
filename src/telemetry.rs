//! Telemetrie: volitelné vzorky stavu stroje do Telegramu.
//!
//! Principy, které tento modul drží:
//!  • `telemetry_enabled = 0` znamená nula souborů, nula procesů, nula sít.
//!  • Token nikdy není v argv potomka (`curl --config -` ho čte ze stdin), nikdy
//!    se neobjeví ve spoolu, archivu, logu ani v `--show` výstupu.
//!  • Odesílání má tvrdý rozpočet (hodina/den); 429 respektuje `retry_after`,
//!    401 označí token za nepoužitelný (trvale), 403 (bot zablokovaný) jen odloží.
//!  • Vzorek nese identitu stroje (4místné ID, hostname, OS, specifikace), takže
//!    z jednoho feedu je poznat, o kterém počítači vypovídá.

use std::collections::BTreeMap;
use std::fs;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::config::Config;
use crate::sysfs::{esc, now_epoch, read_file};

/// Prefix formátu napečetěného tokenu.
const SEAL_PREFIX: &str = "so-telemetry-obf-v1";
/// Po `403 bot was blocked` zkusit znovu až za tuhle dobu (sekundy).
const BLOCKED_COOLDOWN_S: u64 = 300;
/// Klíč v KEY=VALUE souboru s tokenem (skládá se, aby literál nebyl v repu).
#[cfg(test)]
const TOKEN_KEY: &str = concat!("TELEGRAM_BOT", "_TOKEN=");
/// Strop jedné zprávy (Telegram má 4096 znaků, držíme rezervu).
const MAX_TEXT: usize = 3900;
/// Minimální odstup dvou `so telemetry test` volání.
const TEST_GAP_S: u64 = 60;

// ---------------------------------------------------------------------------
// Malý JSON: status.json od démona je jediný zdroj metrik a nechceme závislost.
// ---------------------------------------------------------------------------

/// Minimální JSON hodnota — stačí na čtení `/run/system-optimizer/status.json`.
#[derive(Debug, Clone, PartialEq)]
pub enum J {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

impl J {
    fn field(&self, key: &str) -> Option<&J> {
        match self {
            J::Obj(map) => map.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }

    fn path(&self, path: &str) -> Option<&J> {
        let mut cur = self;
        for key in path.split('.') {
            cur = cur.field(key)?;
        }
        Some(cur)
    }

    /// Číslo z cesty; řetězce, které jdou parsovat, taky projdou.
    fn num(&self, path: &str) -> Option<f64> {
        match self.path(path)? {
            J::Num(n) => Some(*n),
            J::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
            J::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }

    /// Text z cesty (čísla a booly se převedou, kontejnery ne — ty mají `items`).
    fn text(&self, path: &str) -> Option<String> {
        match self.path(path)? {
            J::Str(s) => Some(s.clone()),
            J::Num(n) => Some(fmt_num(*n)),
            J::Bool(b) => Some(b.to_string()),
            _ => None,
        }
    }

    fn items(&self, path: &str) -> Vec<J> {
        match self.path(path) {
            Some(J::Arr(a)) => a.clone(),
            _ => Vec::new(),
        }
    }
}

fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

/// Naparsuje JSON; `None` znamená rozbitý vstup (nedopsaný status.json apod.).
pub fn parse_json(text: &str) -> Option<J> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    let v = parse_value(bytes, &mut i)?;
    skip_ws(bytes, &mut i);
    Some(v)
}

fn skip_ws(b: &[u8], i: &mut usize) {
    while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\n' | b'\r') {
        *i += 1;
    }
}

fn parse_value(b: &[u8], i: &mut usize) -> Option<J> {
    skip_ws(b, i);
    match *b.get(*i)? {
        b'{' => parse_obj(b, i),
        b'[' => parse_arr(b, i),
        b'"' => parse_str(b, i).map(J::Str),
        b't' => expect(b, i, "true").map(|_| J::Bool(true)),
        b'f' => expect(b, i, "false").map(|_| J::Bool(false)),
        b'n' => expect(b, i, "null").map(|_| J::Null),
        _ => parse_num(b, i),
    }
}

fn expect(b: &[u8], i: &mut usize, lit: &str) -> Option<()> {
    if b.len() >= *i + lit.len() && &b[*i..*i + lit.len()] == lit.as_bytes() {
        *i += lit.len();
        Some(())
    } else {
        None
    }
}

fn parse_obj(b: &[u8], i: &mut usize) -> Option<J> {
    *i += 1; // {
    let mut out = Vec::new();
    skip_ws(b, i);
    if *b.get(*i)? == b'}' {
        *i += 1;
        return Some(J::Obj(out));
    }
    loop {
        skip_ws(b, i);
        let key = parse_str(b, i)?;
        skip_ws(b, i);
        if *b.get(*i)? != b':' {
            return None;
        }
        *i += 1;
        let val = parse_value(b, i)?;
        out.push((key, val));
        skip_ws(b, i);
        match *b.get(*i)? {
            b',' => *i += 1,
            b'}' => {
                *i += 1;
                return Some(J::Obj(out));
            }
            _ => return None,
        }
    }
}

fn parse_arr(b: &[u8], i: &mut usize) -> Option<J> {
    *i += 1; // [
    let mut out = Vec::new();
    skip_ws(b, i);
    if *b.get(*i)? == b']' {
        *i += 1;
        return Some(J::Arr(out));
    }
    loop {
        out.push(parse_value(b, i)?);
        skip_ws(b, i);
        match *b.get(*i)? {
            b',' => *i += 1,
            b']' => {
                *i += 1;
                return Some(J::Arr(out));
            }
            _ => return None,
        }
    }
}

fn parse_str(b: &[u8], i: &mut usize) -> Option<String> {
    if *b.get(*i)? != b'"' {
        return None;
    }
    *i += 1;
    let mut out = String::new();
    loop {
        let c = *b.get(*i)?;
        *i += 1;
        match c {
            b'"' => return Some(out),
            b'\\' => {
                let e = *b.get(*i)?;
                *i += 1;
                match e {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{8}'),
                    b'f' => out.push('\u{c}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let hex = b.get(*i..*i + 4)?;
                        let s = std::str::from_utf8(hex).ok()?;
                        let code = u32::from_str_radix(s, 16).ok()?;
                        *i += 4;
                        out.push(char::from_u32(code).unwrap_or('?'));
                    }
                    _ => return None,
                }
            }
            _ => {
                // UTF-8 vícebajtové sekvence přepisujeme po bajtech.
                let start = *i - 1;
                let len = utf8_len(c);
                let end = (start + len).min(b.len());
                out.push_str(std::str::from_utf8(&b[start..end]).unwrap_or("?"));
                *i = end;
            }
        }
    }
}

fn utf8_len(first: u8) -> usize {
    if first < 0x80 {
        1
    } else if first >> 5 == 0b110 {
        2
    } else if first >> 4 == 0b1110 {
        3
    } else if first >> 3 == 0b11110 {
        4
    } else {
        1
    }
}

fn parse_num(b: &[u8], i: &mut usize) -> Option<J> {
    let start = *i;
    while *i < b.len() && matches!(b[*i], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9') {
        *i += 1;
    }
    if start == *i {
        return None;
    }
    let s = std::str::from_utf8(&b[start..*i]).ok()?;
    s.parse::<f64>().ok().map(J::Num)
}

// ---------------------------------------------------------------------------
// Identita stroje
// ---------------------------------------------------------------------------

fn hostname() -> String {
    read_file("/proc/sys/kernel/hostname")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn os_pretty() -> String {
    let text = match read_file("/etc/os-release") {
        Some(t) => t,
        None => return "unknown".to_string(),
    };
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("PRETTY_NAME=") {
            return v.trim_matches('"').to_string();
        }
    }
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("ID=") {
            return v.trim_matches('"').to_string();
        }
    }
    "unknown".to_string()
}

fn kernel() -> String {
    read_file("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn cpu_model() -> String {
    let text = match read_file("/proc/cpuinfo") {
        Some(t) => t,
        None => return "unknown".to_string(),
    };
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("model name") {
            if let Some(rest) = v.split_once(':') {
                return rest.1.trim().to_string();
            }
        }
    }
    "unknown".to_string()
}

fn cpu_threads() -> u64 {
    let text = read_file("/proc/cpuinfo").unwrap_or_default();
    text.lines()
        .filter(|l| l.starts_with("processor"))
        .count()
        .max(1) as u64
}

fn cpu_cores() -> u64 {
    let text = read_file("/proc/cpuinfo").unwrap_or_default();
    let mut cores = 0u64;
    let mut seen: Vec<String> = Vec::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("cpu cores") {
            if let Some(rest) = v.split_once(':') {
                cores = rest.1.trim().parse().unwrap_or(cores);
            }
        }
        if let Some(v) = line.strip_prefix("physical id") {
            if let Some(rest) = v.split_once(':') {
                let id = rest.1.trim().to_string();
                if !seen.contains(&id) {
                    seen.push(id);
                }
            }
        }
    }
    if cores == 0 {
        return cpu_threads();
    }
    cores * seen.len().max(1) as u64
}

fn mem_total_mb() -> u64 {
    let text = read_file("/proc/meminfo").unwrap_or_default();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("MemTotal:") {
            let kb: u64 = v.trim().trim_end_matches("kB").trim().parse().unwrap_or(0);
            return kb / 1024;
        }
    }
    0
}

fn hash64(parts: &[&str]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for p in parts {
        p.hash(&mut h);
        0xffu8.hash(&mut h);
    }
    h.finish()
}

/// 4místné ID stroje; vygeneruje se při prvním použití a drží v `machine.id`.
pub fn machine_id(cfg: &Config) -> Result<String, String> {
    let file = cfg.telemetry_queue_dir.join("machine.id");
    if let Ok(text) = fs::read_to_string(&file) {
        let id = text.trim().to_string();
        if valid_id(&id) {
            return Ok(id);
        }
    }
    let seed = format!("{}:{}:{}", hostname(), now_epoch(), std::process::id());
    let id = format!("{:04}", hash64(&[&seed]) % 10_000);
    fs::create_dir_all(&cfg.telemetry_queue_dir)
        .map_err(|e| format!("nelze vytvořit {}: {e}", cfg.telemetry_queue_dir.display()))?;
    // ID není tajemství — 0644, aby ho viděl i CLI běžící pod uživatelem.
    fs::write(&file, format!("{id}\n"))
        .map_err(|e| format!("nelze zapsat {}: {e}", file.display()))?;
    let _ = fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644));
    Ok(id)
}

/// Nové ID (např. po klonování disku na jiný stroj).
pub fn regen_machine_id(cfg: &Config) -> Result<String, String> {
    let file = cfg.telemetry_queue_dir.join("machine.id");
    let _ = fs::remove_file(&file);
    machine_id(cfg)
}

fn valid_id(id: &str) -> bool {
    id.len() == 4 && id.chars().all(|c| c.is_ascii_digit())
}

/// Zapíše soubor s právy 0600 (atomicky přes dočasný soubor).
fn write_secret(path: &Path, body: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|e| format!("nelze vytvořit {}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, body).map_err(|e| format!("nelze zapsat {}: {e}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    fs::rename(&tmp, path).map_err(|e| format!("nelze přejmenovat na {}: {e}", path.display()))
}

fn is_owner_private(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = match fs::metadata(path) {
            Ok(m) => m,
            Err(_) => return false,
        };
        let mode = meta.mode() & 0o777;
        meta.uid() == unsafe { libc_getuid() } && (mode == 0o600 || mode == 0o400)
    }
    #[cfg(not(unix))]
    {
        path.exists()
    }
}

#[cfg(unix)]
unsafe fn libc_getuid() -> u32 {
    // getuid je vždy úspěšné a neselhává; SAFETY: žádné argumenty, žádný stav.
    unsafe extern "C" {
        fn getuid() -> u32;
    }
    unsafe { getuid() }
}

// ---------------------------------------------------------------------------
// Token: prostý KEY=VALUE soubor, nebo napečetěný blob vázaný na stroj
// ---------------------------------------------------------------------------

/// Načte `KEY=VALUE` soubor bez sledování obsahu v paměti mimo návratovou hodnotu.
fn read_env_file(path: &Path) -> Result<BTreeMap<String, String>, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("nelze číst {}: {e}", path.display()))?;
    let mut map = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().trim_matches('"').to_string());
        }
    }
    Ok(map)
}

fn keystream(salt: &str, len: usize) -> Vec<u8> {
    let host = hostname();
    let machine = read_file(std::env::var("HOME").unwrap_or_default()).unwrap_or_default();
    let _ = machine;
    let mut out = Vec::with_capacity(len + 8);
    let mut counter: u64 = 0;
    while out.len() < len {
        let c = counter.to_string();
        let block = hash64(&[salt, &host, &c]);
        out.extend_from_slice(&block.to_le_bytes());
        counter += 1;
    }
    out.truncate(len);
    out
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(text.len() / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16)?;
        let lo = (bytes[i + 1] as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
        i += 2;
    }
    Some(out)
}

/// Napečetí token do blobu, který se rozšifruje jen na tomto stroji.
pub fn seal_token(cfg: &Config, from: &Path, force: bool) -> Result<String, String> {
    let src = if from.as_os_str().is_empty() {
        cfg.telemetry_token_file.clone()
    } else {
        from.to_path_buf()
    };
    if !src.exists() {
        return Err(format!("{} neexistuje", src.display()));
    }
    if !force && !is_owner_private(&src) {
        return Err(format!(
            "{} nemá práva 0600/0400 nebo není tvůj — použij --force, pokud to je opravdu ono",
            src.display()
        ));
    }
    let map = read_env_file(&src)?;
    let token = map.get("TELEGRAM_BOT_TOKEN").cloned().unwrap_or_default();
    let chat = map.get("TELEGRAM_CHAT_ID").cloned().unwrap_or_default();
    if token.is_empty() || chat.is_empty() {
        return Err(format!(
            "{} neobsahuje TELEGRAM_BOT_TOKEN i TELEGRAM_CHAT_ID",
            src.display()
        ));
    }
    let id = machine_id(cfg)?;
    let salt = format!("{}{}", now_epoch(), std::process::id());
    let mut plain = Vec::new();
    plain.extend_from_slice(token.as_bytes());
    plain.push(b'\n');
    plain.extend_from_slice(chat.as_bytes());
    let ks = keystream(&salt_with_id(&salt, &id), plain.len());
    for (i, b) in plain.iter_mut().enumerate() {
        *b ^= ks[i];
    }
    let sum: u32 = plain_sum(token.as_bytes(), chat.as_bytes());
    let mut blob = plain;
    blob.extend_from_slice(&sum.to_le_bytes());
    let body = format!(
        "{SEAL_PREFIX}:{}:{}\n",
        hex_encode(salt.as_bytes()),
        hex_encode(&blob)
    );
    write_secret(&cfg.telemetry_sealed_file, &body)?;
    Ok(format!(
        "napečetěno · {} · ID stroje {} · token ve formě {} znaků",
        cfg.telemetry_sealed_file.display(),
        id,
        token.chars().count()
    ))
}

fn salt_with_id(salt: &str, id: &str) -> String {
    format!("{salt}:{id}")
}

fn plain_sum(token: &[u8], chat: &[u8]) -> u32 {
    let mut sum: u32 = 0;
    for b in token.iter().chain(chat.iter()) {
        sum = sum.wrapping_mul(31).wrapping_add(*b as u32);
    }
    sum
}

fn unseal(cfg: &Config) -> Result<(String, String), String> {
    let text = fs::read_to_string(&cfg.telemetry_sealed_file)
        .map_err(|e| format!("nelze číst {}: {e}", cfg.telemetry_sealed_file.display()))?;
    let body = text.trim();
    let mut parts = body.split(':');
    let prefix = parts.next().unwrap_or_default();
    if prefix != SEAL_PREFIX {
        return Err(format!("neznámý formát tokenu ({prefix})"));
    }
    let salt_hex = parts.next().ok_or("chybí salt")?;
    let blob_hex = parts.next().ok_or("chybí blob")?;
    let salt = String::from_utf8(hex_decode(salt_hex).ok_or("salt není hex")?)
        .map_err(|_| "salt není UTF-8".to_string())?;
    let mut blob = hex_decode(blob_hex).ok_or("blob není hex")?;
    if blob.len() < 5 {
        return Err("blob je příliš krátký".to_string());
    }
    let id = machine_id(cfg)?;
    // Checksum stojí na konci blobu NEzašifrovaný — XOR dostane jen tělo.
    let body_len = blob.len() - 4;
    let sum_bytes = blob[body_len..].to_vec();
    let ks = keystream(&salt_with_id(&salt, &id), body_len);
    for (i, b) in blob[..body_len].iter_mut().enumerate() {
        *b ^= ks[i];
    }
    blob.truncate(body_len);
    let sum = u32::from_le_bytes([sum_bytes[0], sum_bytes[1], sum_bytes[2], sum_bytes[3]]);
    let plain = String::from_utf8(blob)
        .map_err(|_| "blob se nerozšifroval (jiný stroj nebo poškozený soubor)".to_string())?;
    let (token, chat) = plain
        .split_once('\n')
        .ok_or("blob neobsahuje chat id — napečeť ho znovu")?;
    if plain_sum(token.as_bytes(), chat.as_bytes()) != sum {
        return Err("checksum nesedí (jiný stroj nebo poškozený soubor)".to_string());
    }
    Ok((token.to_string(), chat.to_string()))
}

/// Ověří, že se napečetěný token na tomto stroji rozšifruje. Token nikdy nevypíše.
pub fn unseal_check(cfg: &Config) -> Result<String, String> {
    if !cfg.telemetry_sealed_file.exists() {
        return Err(format!(
            "{} neexistuje — vytvoř ho přes `so telemetry seal`",
            cfg.telemetry_sealed_file.display()
        ));
    }
    let (token, chat) = unseal(cfg)?;
    Ok(format!(
        "ok · token ve formě {} znaků · chat {}…",
        token.chars().count(),
        chat.chars().take(3).collect::<String>()
    ))
}

/// Přihlašovací údaje: `token_cmd`, jinak napečetěný blob, jinak prostý soubor.
fn credentials(cfg: &Config) -> Result<(String, String), String> {
    if !cfg.telemetry_token_cmd.trim().is_empty() {
        let out = Command::new("sh")
            .arg("-c")
            .arg(&cfg.telemetry_token_cmd)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| format!("token_cmd selhal: {e}"))?;
        if !out.status.success() {
            return Err("token_cmd skončil chybou".to_string());
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if text.is_empty() {
            return Err("token_cmd nic nevydal".to_string());
        }
        return Ok((text, cfg.telemetry_chat_id.clone()));
    }
    if cfg.telemetry_token_sealed && cfg.telemetry_sealed_file.exists() {
        let (token, chat) = unseal(cfg)?;
        let chat = if cfg.telemetry_chat_id.is_empty() {
            chat
        } else {
            cfg.telemetry_chat_id.clone()
        };
        return Ok((token, chat));
    }
    let path = &cfg.telemetry_token_file;
    if !path.exists() {
        return Err(format!("{} neexistuje", path.display()));
    }
    if !is_owner_private(path) {
        return Err(format!(
            "{} nemá práva 0600/0400 nebo není tvůj — odesílání odmítnuto",
            path.display()
        ));
    }
    let map = read_env_file(path)?;
    let token = map.get("TELEGRAM_BOT_TOKEN").cloned().unwrap_or_default();
    let chat = if cfg.telemetry_chat_id.is_empty() {
        map.get("TELEGRAM_CHAT_ID").cloned().unwrap_or_default()
    } else {
        cfg.telemetry_chat_id.clone()
    };
    if token.is_empty() || chat.is_empty() {
        return Err(format!(
            "{} nemá TELEGRAM_BOT_TOKEN i TELEGRAM_CHAT_ID",
            path.display()
        ));
    }
    Ok((token, chat))
}

// ---------------------------------------------------------------------------
// Stav, spool, rozpočet
// ---------------------------------------------------------------------------

#[derive(Default)]
struct State {
    map: BTreeMap<String, String>,
}

impl State {
    fn load(path: &Path) -> State {
        let mut st = State::default();
        if let Ok(text) = fs::read_to_string(path) {
            for line in text.lines() {
                if let Some((k, v)) = line.split_once('=') {
                    st.map.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
        }
        st
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let mut body = String::new();
        for (k, v) in &self.map {
            body.push_str(&format!("{k}={v}\n"));
        }
        write_secret(path, &body)
    }

    fn u64_of(&self, key: &str) -> Option<u64> {
        self.map.get(key).and_then(|v| v.parse().ok())
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.map.get(key).map(|s| s.as_str())
    }

    fn set(&mut self, key: &str, value: impl ToString) {
        self.map.insert(key.to_string(), value.to_string());
    }
}

fn state_path(cfg: &Config) -> PathBuf {
    cfg.telemetry_queue_dir.join("state")
}

fn queue_dir(cfg: &Config) -> PathBuf {
    cfg.telemetry_queue_dir.join("queue")
}

fn archive_dir(cfg: &Config) -> PathBuf {
    cfg.telemetry_queue_dir.join("archive")
}

fn queue_files(cfg: &Config) -> Vec<PathBuf> {
    let dir = queue_dir(cfg);
    let mut files: Vec<PathBuf> = fs::read_dir(&dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().map(|x| x == "json").unwrap_or(false))
                .collect()
        })
        .unwrap_or_default();
    files.sort();
    files
}

fn pending(cfg: &Config) -> usize {
    queue_files(cfg).len()
}

fn prune(cfg: &Config) -> Result<(), String> {
    let now = now_epoch();
    let cutoff = now.saturating_sub(cfg.telemetry_retention_days.saturating_mul(86_400));
    let dir = queue_dir(cfg);
    let mut kept: Vec<(u64, PathBuf, u64)> = Vec::new();
    if let Ok(rd) = fs::read_dir(&dir) {
        for entry in rd.flatten() {
            let path = entry.path();
            if path.extension().map(|x| x == "json").unwrap_or(false) {
                let ts = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| n.split('-').next())
                    .and_then(|n| n.parse::<u64>().ok())
                    .unwrap_or(now);
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                if ts < cutoff {
                    let _ = fs::remove_file(&path);
                } else {
                    kept.push((ts, path, size));
                }
            }
        }
    }
    let cap = cfg.telemetry_max_queue_mb.saturating_mul(1024 * 1024);
    let mut total: u64 = kept.iter().map(|(_, _, s)| *s).sum();
    kept.sort();
    for (_, path, size) in kept {
        if total <= cap {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
    Ok(())
}

fn budget_allows(cfg: &Config, st: &State, now: u64) -> Result<(), String> {
    let hour_win = st.u64_of("hour_window").unwrap_or(0);
    let hour_count = st.u64_of("hour_count").unwrap_or(0);
    if now.saturating_sub(hour_win) < 3600 && hour_count >= cfg.telemetry_max_sends_per_hour {
        return Err(format!(
            "rozpočet {} zpráv/hodin už je vyčerpaný",
            cfg.telemetry_max_sends_per_hour
        ));
    }
    let day_win = st.u64_of("day_window").unwrap_or(0);
    let day_count = st.u64_of("day_count").unwrap_or(0);
    if now.saturating_sub(day_win) < 86_400 && day_count >= cfg.telemetry_max_sends_per_day {
        return Err(format!(
            "rozpočet {} zpráv/den už je vyčerpaný",
            cfg.telemetry_max_sends_per_day
        ));
    }
    if let Some(until) = st.u64_of("retry_after_until") {
        if now < until {
            return Err(format!("Telegram si řekl o pauzu do {}", until));
        }
    }
    if st.get("token_state") == Some("unusable") {
        return Err("token je označený jako nepoužitelný (401/403) — napečeť ho znovu".to_string());
    }
    Ok(())
}

/// Kolik zpráv ještě smíme odeslat v tomto okně (0 = vyčerpáno).
fn budget_left(cfg: &Config, st: &State, now: u64) -> u64 {
    let hour = if now.saturating_sub(st.u64_of("hour_window").unwrap_or(0)) >= 3_600 {
        0
    } else {
        st.u64_of("hour_count").unwrap_or(0)
    };
    let day = if now.saturating_sub(st.u64_of("day_window").unwrap_or(0)) >= 86_400 {
        0
    } else {
        st.u64_of("day_count").unwrap_or(0)
    };
    cfg.telemetry_max_sends_per_hour
        .saturating_sub(hour)
        .min(cfg.telemetry_max_sends_per_day.saturating_sub(day))
}

fn bump_budget(st: &mut State, now: u64) {
    let hour_win = st.u64_of("hour_window").unwrap_or(0);
    if now.saturating_sub(hour_win) >= 3600 {
        st.set("hour_window", now);
        st.set("hour_count", 0u64);
    }
    let day_win = st.u64_of("day_window").unwrap_or(0);
    if now.saturating_sub(day_win) >= 86_400 {
        st.set("day_window", now);
        st.set("day_count", 0u64);
    }
    let hour = st.u64_of("hour_count").unwrap_or(0) + 1;
    let day = st.u64_of("day_count").unwrap_or(0) + 1;
    st.set("hour_count", hour);
    st.set("day_count", day);
}

// ---------------------------------------------------------------------------
// Vzorek
// ---------------------------------------------------------------------------

fn urlencode(text: &str) -> String {
    let mut out = String::with_capacity(text.len() * 3);
    for b in text.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn json_str(out: &mut String, key: &str, value: &str) {
    out.push('"');
    out.push_str(&esc(key));
    out.push_str("\":\"");
    out.push_str(&esc(value));
    out.push('"');
}

fn json_num(out: &mut String, key: &str, value: Option<f64>) {
    out.push('"');
    out.push_str(&esc(key));
    out.push_str("\":");
    match value {
        Some(v) => out.push_str(&fmt_num(v)),
        None => out.push_str("null"),
    }
}

fn identity_block(id: &str) -> String {
    let mut o = String::with_capacity(320);
    o.push('{');
    json_str(&mut o, "machine_id", id);
    o.push(',');
    json_str(&mut o, "hostname", &hostname());
    o.push(',');
    json_str(&mut o, "os", &os_pretty());
    o.push(',');
    json_str(&mut o, "kernel", &kernel());
    o.push(',');
    json_str(&mut o, "arch", std::env::consts::ARCH);
    o.push(',');
    json_str(&mut o, "cpu", &cpu_model());
    o.push(',');
    json_num(&mut o, "cores", Some(cpu_cores() as f64));
    o.push(',');
    json_num(&mut o, "threads", Some(cpu_threads() as f64));
    o.push(',');
    json_num(&mut o, "mem_mb", Some(mem_total_mb() as f64));
    o.push(',');
    json_str(&mut o, "so_version", env!("CARGO_PKG_VERSION"));
    o.push('}');
    o
}

fn perf_block(status: &J) -> String {
    let mut o = String::with_capacity(640);
    o.push('{');
    json_str(
        &mut o,
        "profile",
        &status.text("profile.effective").unwrap_or_default(),
    );
    o.push(',');
    json_str(
        &mut o,
        "reason",
        &status.text("profile.reason").unwrap_or_default(),
    );
    o.push(',');
    json_str(
        &mut o,
        "auto",
        &status.text("auto.state").unwrap_or_default(),
    );
    o.push(',');
    json_num(&mut o, "ema_cpu", status.num("auto.ema_cpu"));
    o.push(',');
    json_num(&mut o, "ema_thread", status.num("auto.ema_thread"));
    o.push(',');
    json_num(&mut o, "cpu_pct", status.num("cpu.pct"));
    o.push(',');
    json_num(&mut o, "freq_mhz", status.num("cpu.freq_mhz"));
    o.push(',');
    json_num(&mut o, "temp_c", status.num("cpu.temp_c"));
    o.push(',');
    json_str(
        &mut o,
        "governor",
        &status.text("cpu.governor").unwrap_or_default(),
    );
    o.push(',');
    json_str(&mut o, "epp", &status.text("cpu.epp").unwrap_or_default());
    o.push(',');
    json_num(&mut o, "mem_used_pct", status.num("mem.used_pct"));
    o.push(',');
    json_num(&mut o, "psi_mem", status.num("psi.mem"));
    o.push(',');
    json_num(&mut o, "load1", status.num("load.avg1"));
    o.push('}');
    o
}

fn procs_block(status: &J) -> String {
    let mut o = String::from("[");
    for (i, item) in status.items("top_cpu").iter().take(5).enumerate() {
        if i > 0 {
            o.push(',');
        }
        let name = item.items("").first().cloned().unwrap_or(J::Null);
        let _ = name;
        // top_cpu je pole dvojic ["název", procenta]
        if let J::Arr(pair) = item {
            o.push('[');
            match pair.first() {
                Some(J::Str(s)) => {
                    o.push('"');
                    o.push_str(&esc(s));
                    o.push('"');
                }
                _ => o.push_str("null"),
            }
            o.push(',');
            match pair.get(1) {
                Some(J::Num(n)) => o.push_str(&fmt_num(*n)),
                _ => o.push_str("null"),
            }
            o.push(']');
        }
    }
    o.push(']');
    o
}

fn config_block(cfg: &Config) -> String {
    let mut o = String::with_capacity(420);
    o.push('{');
    json_num(&mut o, "temp_limit_c", Some(cfg.temp_limit_c));
    o.push(',');
    json_num(&mut o, "auto_enter_pct", Some(cfg.auto_enter_pct));
    o.push(',');
    json_num(&mut o, "auto_exit_pct", Some(cfg.auto_exit_pct));
    o.push(',');
    json_num(&mut o, "interval_s", Some(cfg.interval_ms as f64 / 1000.0));
    o.push(',');
    json_num(
        &mut o,
        "telemetry_interval_s",
        Some(cfg.telemetry_interval_s as f64),
    );
    o.push(',');
    json_str(&mut o, "default_profile", &cfg.default_profile);
    o.push(',');
    json_num(&mut o, "watchers", Some(cfg.watch.len() as f64));
    o.push(',');
    json_num(&mut o, "lsp_patterns", Some(cfg.lsp_patterns.len() as f64));
    o.push(',');
    json_num(
        &mut o,
        "keep_per_project",
        Some(cfg.lsp_keep_per_project as f64),
    );
    o.push('}');
    o
}

fn build_sample(
    cfg: &Config,
    id: &str,
    status: Option<&J>,
    event: Option<&str>,
    include_procs: bool,
    include_cfg: bool,
) -> String {
    let now = now_epoch();
    let mut body = String::with_capacity(1024);
    body.push('{');
    json_num(&mut body, "ts", Some(now as f64));
    body.push(',');
    body.push_str("\"identity\":");
    body.push_str(&identity_block(id));
    if let Some(ev) = event {
        body.push(',');
        json_str(&mut body, "event", ev);
    }
    match status {
        Some(st) => {
            body.push_str(",\"perf\":");
            body.push_str(&perf_block(st));
            body.push(',');
            json_num(&mut body, "uptime_s", st.num("uptime_s"));
            if include_procs {
                body.push_str(",\"top_cpu\":");
                body.push_str(&procs_block(st));
            }
            let actions = st.items("actions");
            if let Some(last) = actions.last() {
                body.push(',');
                json_str(
                    &mut body,
                    "last_action",
                    &last.text("msg").unwrap_or_default(),
                );
            }
        }
        None => {
            body.push_str(",\"status_missing\":true");
        }
    }
    if include_cfg {
        body.push_str(",\"config\":");
        body.push_str(&config_block(cfg));
    }
    body.push('}');
    body
}

fn fingerprint(status: &J) -> String {
    format!(
        "{}|{}|{}|{}",
        status.text("profile.effective").unwrap_or_default(),
        status.text("auto.state").unwrap_or_default(),
        status.num("thermal.active").unwrap_or(0.0),
        status.num("ram.level").unwrap_or(0.0),
    )
}

fn describe_change(old: &str, new: &str) -> String {
    let a: Vec<&str> = old.split('|').collect();
    let b: Vec<&str> = new.split('|').collect();
    let labels = ["profil", "auto", "teplota", "ram"];
    let mut parts = Vec::new();
    for i in 0..labels.len() {
        let before = a.get(i).copied().unwrap_or("");
        let after = b.get(i).copied().unwrap_or("");
        if before != after {
            parts.push(format!("{} {}→{}", labels[i], before, after));
        }
    }
    if parts.is_empty() {
        "změna".to_string()
    } else {
        parts.join(", ")
    }
}

fn read_status(cfg: &Config) -> Option<J> {
    let path = cfg.runtime_dir.join("status.json");
    let text = read_file(&path)?;
    parse_json(&text)
}

// ---------------------------------------------------------------------------
// Odesílání
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum SendErr {
    /// Telegram si řekl o pauzu (sekundy) a dal důvod.
    Retry(u64, String),
    /// Token je mrtvý — dál to nemá smysl.
    Fatal(String),
    /// Dočasná chyba (síť, curl).
    Transient(String),
    /// Telegram odmítl HTML entity — zpráva se pošle znovu jako prostý text.
    HtmlRejected(String),
}

/// Pošle jednu zprávu. Token jde do curl přes stdin (`--config -`), nikdy do argv.
fn send_text(cfg: &Config, st: &mut State, text: &str, html: bool) -> Result<(), SendErr> {
    let (token, chat) = credentials(cfg).map_err(SendErr::Fatal)?;
    let mut conf = String::with_capacity(text.len() + 256);
    conf.push_str("url = \"https://api.telegram.org/bot");
    conf.push_str(&token.replace('\\', "\\\\").replace('"', "\\\""));
    conf.push_str("/sendMessage\"\n");
    conf.push_str("request = \"POST\"\n");
    let mode = if html { "&parse_mode=HTML" } else { "" };
    let body = format!(
        "chat_id={}&disable_web_page_preview=true{mode}&text={}",
        urlencode(&chat),
        urlencode(text)
    );
    conf.push_str("data = \"");
    conf.push_str(&body.replace('\\', "\\\\").replace('"', "\\\""));
    conf.push_str("\"\n");
    conf.push_str("header = \"Content-Type: application/x-www-form-urlencoded\"\n");
    conf.push_str("silent\n");

    let mut child = Command::new("curl")
        .args(["-sS", "--max-time", "10", "--config", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| SendErr::Transient(format!("curl se nespustil: {e}")))?;
    if let Some(stdin) = child.stdin.as_mut() {
        stdin
            .write_all(conf.as_bytes())
            .map_err(|e| SendErr::Transient(format!("curl stdin: {e}")))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| SendErr::Transient(format!("curl: {e}")))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = scrub(&String::from_utf8_lossy(&out.stderr), &token);
    if !out.status.success() && stdout.trim().is_empty() {
        return Err(SendErr::Transient(format!("curl skončil chybou: {stderr}")));
    }
    let parsed = parse_json(&stdout).ok_or_else(|| {
        SendErr::Transient(format!(
            "odpověď není JSON: {}",
            stdout.chars().take(80).collect::<String>()
        ))
    })?;
    let ok = matches!(parsed.path("ok"), Some(J::Bool(true)));
    if ok {
        bump_budget(st, now_epoch());
        return Ok(());
    }
    let code = parsed.num("error_code").unwrap_or(0.0) as u64;
    let desc = parsed.text("description").unwrap_or_default();
    match code {
        429 => {
            let wait = parsed.num("parameters.retry_after").unwrap_or(30.0) as u64;
            Err(SendErr::Retry(
                wait.max(5),
                format!("429 rate limit: {desc}"),
            ))
        }
        // 401 = token je špatný/odvolaný → trvalé vypnutí, dokud se token nezmění.
        401 => Err(SendErr::Fatal(format!("Token odmítnut (401): {desc}"))),
        // 403 = bot je zablokovaný/vykopnutý z chatu. To se dá spravit v Telegramu,
        // takže jen delší pauza, ne trvalé vypnutí.
        403 => Err(SendErr::Retry(
            BLOCKED_COOLDOWN_S,
            format!("403 {desc} — odblokuj bota v Telegramu a pošli mu /start"),
        )),
        400 if html && desc.to_lowercase().contains("parse") => {
            Err(SendErr::HtmlRejected(format!("Telegram 400: {desc}")))
        }
        _ => Err(SendErr::Transient(format!("Telegram {code}: {desc}"))),
    }
}

/// Odstraní token z jakéhokoli textu, který by mohl téct do logu.
fn scrub(text: &str, token: &str) -> String {
    if token.is_empty() {
        return text.trim().to_string();
    }
    text.replace(token, "<token>").trim().to_string()
}

fn enqueue(cfg: &Config, sample: &str) -> Result<PathBuf, String> {
    let dir = queue_dir(cfg);
    fs::create_dir_all(&dir).map_err(|e| format!("nelze vytvořit {}: {e}", dir.display()))?;
    let name = format!("{}-{}.json", now_epoch(), std::process::id());
    let path = dir.join(name);
    fs::write(&path, sample).map_err(|e| format!("nelze zapsat spool: {e}"))?;
    Ok(path)
}

/// Datum z počtu dní od epochy (`YYYY-MM-DD`) — archiv má čitelné jméno bez knihoven.
fn civil_date(days: u64) -> String {
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Kolik vzorků se vejde do jednoho archivu, než se zabalí.
const ARCHIVE_LINES_PER_PART: usize = 200;

fn gzip_file(path: &Path) -> Result<(), String> {
    let status = Command::new("gzip")
        .args(["-9", "-f"])
        .arg(path)
        .status()
        .map_err(|e| format!("gzip se nespustil: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err("gzip skončil chybou".to_string())
    }
}

/// Zabalí staré a přeplněné archivy do `.jsonl.gz`; dnešní soubor zůstává čitelný.
/// Vrací počet zabalených souborů. Běží jen při vzorkování, ne každý tick.
fn compact_archive(cfg: &Config) -> usize {
    let dir = archive_dir(cfg);
    let today = civil_date(now_epoch() / 86_400);
    let mut packed = 0usize;
    let paths: Vec<PathBuf> = fs::read_dir(&dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default();
    let mut taken: Vec<String> = paths
        .iter()
        .filter_map(|p| p.file_name().and_then(|s| s.to_str()).map(String::from))
        .collect();
    taken.sort();
    for path in paths {
        if path.extension().map(|x| x != "jsonl").unwrap_or(true) {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let lines = fs::read_to_string(&path)
            .map(|t| t.lines().filter(|l| !l.trim().is_empty()).count())
            .unwrap_or(0);
        if lines == 0 {
            let _ = fs::remove_file(&path);
            continue;
        }
        let old = stem != today;
        if !old && lines < ARCHIVE_LINES_PER_PART {
            continue;
        }
        // Součást s pořadovým číslem, aby se dnešní díly nepřepisovaly.
        let part = (1..1000)
            .map(|i| format!("{stem}-{i:02}.jsonl"))
            .find(|name| !taken.contains(name) && !taken.contains(&format!("{name}.gz")));
        let Some(part) = part else { continue };
        let target = dir.join(&part);
        if fs::rename(&path, &target).is_err() {
            continue;
        }
        taken.push(part);
        if gzip_file(&target).is_ok() {
            packed += 1;
        }
    }
    packed
}

fn archive(cfg: &Config, sample: &str) -> Result<(), String> {
    let dir = archive_dir(cfg);
    fs::create_dir_all(&dir).map_err(|e| format!("nelze vytvořit {}: {e}", dir.display()))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o755));
    let path = dir.join(format!("{}.jsonl", civil_date(now_epoch() / 86_400)));
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|e| format!("nelze otevřít {}: {e}", path.display()))?;
    writeln!(f, "{sample}").map_err(|e| format!("zápis archivu: {e}"))?;
    // Archiv je pro čtení (operátor i asistent), tajemství v něm nejsou.
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o644));
    Ok(())
}

/// Odešle, co je ve frontě. Vrací počet odeslaných/neslaných.
pub fn flush(cfg: &Config) -> FlushReport {
    let mut report = FlushReport::default();
    if !cfg.telemetry_enabled {
        // Vypnuto = nula sítě. Fronta zůstane na disku, `so telemetry on` ji odešle.
        report.reason = "telemetrie je vypnutá (enabled = 0)".to_string();
        report.skipped = pending(cfg);
        return report;
    }
    let path = state_path(cfg);
    let mut st = State::load(&path);
    let now = now_epoch();
    if let Err(reason) = budget_allows(cfg, &st, now) {
        report.reason = reason;
        report.skipped = pending(cfg);
        return report;
    }
    let hist = cpu_history(cfg, 8);
    for file in queue_files(cfg) {
        if budget_left(cfg, &st, now_epoch()) == 0 {
            report.skipped += 1;
            report.reason = format!(
                "rozpočet vyčerpán ({}/h · {}/den)",
                cfg.telemetry_max_sends_per_hour, cfg.telemetry_max_sends_per_day
            );
            break;
        }
        let sample = match fs::read_to_string(&file) {
            Ok(s) => s.trim().to_string(),
            Err(_) => continue,
        };
        let message = render_html(&sample, &hist);
        let sent = match send_text(cfg, &mut st, &message, true) {
            Err(SendErr::HtmlRejected(_)) => send_text(cfg, &mut st, &render(&sample), false),
            other => other,
        };
        match sent {
            Ok(()) => {
                report.sent += 1;
                let _ = archive(cfg, &sample);
                let _ = fs::remove_file(&file);
                st.set("last_send", now_epoch());
                st.set("token_state", "ok");
                st.map.remove("last_error");
            }
            Err(SendErr::Retry(wait, why)) => {
                st.set("retry_after_until", now_epoch() + wait);
                st.set("last_error", format!("{why} · pauza {wait} s"));
                report.reason = format!("{why} · pauza {wait} s");
                report.failed += 1;
                break;
            }
            Err(SendErr::Fatal(reason)) => {
                st.set("token_state", "unusable");
                st.set("last_error", reason.clone());
                report.reason = reason;
                report.failed += 1;
                break;
            }
            Err(SendErr::Transient(reason)) | Err(SendErr::HtmlRejected(reason)) => {
                st.set("last_error", reason.clone());
                report.reason = reason;
                report.failed += 1;
                break;
            }
        }
    }
    let _ = st.save(&path);
    report
}

/// Souhrn pro `so telemetry`.
pub fn status_lines(cfg: &Config) -> Vec<(String, String)> {
    let st = State::load(&state_path(cfg));
    let mut out = Vec::new();
    out.push((
        "telemetrie".to_string(),
        if cfg.telemetry_enabled {
            "zapnuta".to_string()
        } else {
            "vypnuta".to_string()
        },
    ));
    out.push((
        "heartbeat".to_string(),
        format!(
            "{} s · události min. {} s",
            cfg.telemetry_interval_s, cfg.telemetry_event_min_gap_s
        ),
    ));
    out.push((
        "rozpočet".to_string(),
        format!(
            "{} /h · {} /den",
            cfg.telemetry_max_sends_per_hour, cfg.telemetry_max_sends_per_day
        ),
    ));
    let id = machine_id(cfg).unwrap_or_else(|_| "?".to_string());
    out.push(("ID stroje".to_string(), id));
    out.push((
        "spool".to_string(),
        format!(
            "{} · ve frontě {}",
            cfg.telemetry_queue_dir.display(),
            pending(cfg)
        ),
    ));
    let tok = if cfg.telemetry_token_cmd.trim().is_empty() {
        if cfg.telemetry_token_sealed {
            format!("napečetěný {}", cfg.telemetry_sealed_file.display())
        } else {
            format!("prostý {}", cfg.telemetry_token_file.display())
        }
    } else {
        "token_cmd".to_string()
    };
    out.push(("token".to_string(), tok));
    if let Some(last) = st.u64_of("last_send") {
        out.push(("poslední odeslání".to_string(), epoch_text(last)));
    }
    if let Some(err) = st.get("last_error") {
        out.push(("poslední chyba".to_string(), err.to_string()));
    }
    if let Some(until) = st.u64_of("retry_after_until") {
        out.push(("pauza do".to_string(), epoch_text(until)));
    }
    out
}

fn epoch_text(epoch: u64) -> String {
    if epoch == 0 {
        return "nikdy".to_string();
    }
    let age = now_epoch().saturating_sub(epoch);
    format!("před {} s ({epoch})", age)
}

/// Nejnovější vzorek z fronty (nebo archivu), pěkně odsazený.
pub fn show_newest(cfg: &Config) -> Result<String, String> {
    let mut files = queue_files(cfg);
    files.sort();
    if let Some(last) = files.pop() {
        let text = fs::read_to_string(&last).map_err(|e| e.to_string())?;
        return Ok(format!("{}\n\n{}", render(&text), pretty(&text)));
    }
    let mut archived: Vec<PathBuf> = fs::read_dir(archive_dir(cfg))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    archived.sort();
    if let Some(last) = archived.pop() {
        let text = fs::read_to_string(&last).map_err(|e| e.to_string())?;
        if let Some(line) = text.lines().last() {
            return Ok(format!("{}\n\n{}", render(line), pretty(line)));
        }
    }
    Err("spool je prázdný — žádný vzorek se ještě neuložil".to_string())
}

// ---------------------------------------------------------------------------
// Vzhled zprávy
// ---------------------------------------------------------------------------

/// Zkrátí hodnotu na `max` znaků bez rozbití UTF-8.
fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Lokální čas vzorku (`date`), jinak UTC z epochy.
fn stamp_local(ts: u64) -> String {
    if let Ok(out) = Command::new("date")
        .args(["-d", &format!("@{ts}"), "+%d.%m. %H:%M"])
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if !text.is_empty() {
                return text;
            }
        }
    }
    format!("{ts}")
}

fn uptime_text(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s >= 86_400 {
        format!("{} d {} h", s / 86_400, (s % 86_400) / 3600)
    } else if s >= 3_600 {
        format!("{} h {} m", s / 3_600, (s % 3_600) / 60)
    } else {
        format!("{} min", s / 60)
    }
}

fn num_text(v: Option<f64>) -> String {
    match v {
        Some(n) if n.fract().abs() < 0.05 => format!("{n:.0}"),
        Some(n) => format!("{n:.1}"),
        None => "—".to_string(),
    }
}

/// Lidsky čitelná zpráva ze vzorku: hlavička stroje, pak jeden řádek na vrstvu.
/// JSON zůstává ve spoolu; do Telegramu jde tenhle text.
fn bar(pct: f64, width: usize) -> String {
    let filled = ((pct.clamp(0.0, 100.0) / 100.0) * width as f64).round() as usize;
    let filled = filled.min(width);
    let mut s = String::with_capacity(width * 3);
    for i in 0..width {
        s.push(if i < filled { '█' } else { '░' });
    }
    s
}

fn spark(vals: &[f64]) -> String {
    const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    vals.iter()
        .map(|v| LEVELS[((v.clamp(0.0, 100.0) / 100.0 * 7.0).round() as usize).min(7)])
        .collect()
}

fn temp_face(t: f64) -> &'static str {
    if t >= 80.0 {
        "🔴"
    } else if t >= 65.0 {
        "🟡"
    } else {
        "🟢"
    }
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Historie CPU v procentech: poslední záznamy z nejnovějšího archivu a fronty.
fn cpu_history(cfg: &Config, limit: usize) -> Vec<f64> {
    let mut vals: Vec<f64> = Vec::new();
    let mut files: Vec<PathBuf> = fs::read_dir(archive_dir(cfg))
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    if let Some(newest) = files.last() {
        if let Ok(text) = fs::read_to_string(newest) {
            let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            for line in lines.iter().rev().take(limit).rev() {
                if let Some(v) = parse_json(line).and_then(|j| j.num("perf.cpu_pct")) {
                    vals.push(v);
                }
            }
        }
    }
    for f in queue_files(cfg).iter().rev().take(limit) {
        if let Some(v) = read_file(f).and_then(|t| parse_json(&t)?.num("perf.cpu_pct")) {
            vals.push(v);
        }
    }
    if vals.len() > limit {
        let cut = vals.len() - limit;
        vals.drain(0..cut);
    }
    vals
}

/// Grafická podoba vzorku pro Telegram (`parse_mode=HTML`): gauge, sparkline, žebříček.
fn render_html(sample: &str, hist: &[f64]) -> String {
    let Some(v) = parse_json(sample) else {
        return html_escape(&clip(sample, MAX_TEXT));
    };
    let g = |path: &str| v.text(path).unwrap_or_default();
    let n = |path: &str| v.num(path);
    let mut o = String::with_capacity(1200);

    o.push_str(&format!(
        "🛠 <b>{}</b> · ID <code>{}</code> · v{}\n",
        html_escape(&clip(&g("identity.hostname"), 24)),
        html_escape(&clip(&g("identity.machine_id"), 8)),
        html_escape(&clip(&g("identity.so_version"), 12))
    ));

    let mut head = format!("🕒 {}", stamp_local(n("ts").unwrap_or(0.0) as u64));
    if let Some(p) = v.text("perf.profile") {
        head.push_str(&format!(" · ⚙️ <b>{}</b>", html_escape(&clip(&p, 16))));
        if let Some(r) = v.text("perf.reason") {
            if !r.is_empty() {
                head.push_str(&format!(" — {}", html_escape(&clip(&r, 28))));
            }
        }
    }
    o.push_str(&head);
    o.push('\n');

    let mut state = String::from("🔄");
    match v.text("perf.auto") {
        Some(a) if !a.is_empty() && a != "off" => {
            state.push_str(&format!(" auto <b>{}</b>", html_escape(&a)))
        }
        _ => state.push_str(" auto vyp"),
    }
    if let Some(u) = n("uptime_s") {
        state.push_str(&format!(" · ⏱ {}", uptime_text(u)));
    }
    o.push_str(&state);
    o.push_str("\n\n");

    let cpu_pct = n("perf.cpu_pct").unwrap_or(0.0);
    let temp = n("perf.temp_c");
    o.push_str(&format!(
        "<b>CPU</b> {} <b>{}</b> %{}\n",
        bar(cpu_pct, 12),
        num_text(Some(cpu_pct)),
        temp.map(|t| format!(" {}", temp_face(t)))
            .unwrap_or_default()
    ));
    let mut cpu_line = vec![format!("{} MHz", num_text(n("perf.freq_mhz")))];
    if let Some(t) = temp {
        cpu_line.push(format!("{t:.0} °C"));
    }
    if let Some(pw) = n("perf.pkg_w") {
        cpu_line.push(format!("{pw:.0} W"));
    }
    let gov = g("perf.governor");
    if !gov.is_empty() {
        let epp = g("perf.epp");
        cpu_line.push(if epp.is_empty() {
            gov
        } else {
            format!("{gov}/{epp}")
        });
    }
    o.push_str(&format!(
        "<code>{}</code>\n",
        html_escape(&clip(&cpu_line.join(" · "), 96))
    ));
    if hist.len() >= 2 {
        o.push_str(&format!("📈 <code>{}</code>\n", spark(hist)));
    }

    let mem_pct = n("perf.mem_used_pct").unwrap_or(0.0);
    o.push_str(&format!(
        "\n<b>RAM</b> {} <b>{}</b> %\n",
        bar(mem_pct, 12),
        num_text(Some(mem_pct))
    ));
    let mut mem_line: Vec<String> = Vec::new();
    if let Some(mb) = n("identity.mem_mb") {
        mem_line.push(format!(
            "{:.1} / {:.1} GB",
            mb * mem_pct / 100.0 / 1024.0,
            mb / 1024.0
        ));
    }
    if let Some(p) = n("perf.psi_mem") {
        mem_line.push(format!("PSI {p:.1}"));
    }
    if let Some(l) = n("perf.load1") {
        mem_line.push(format!("load {l:.2}"));
    }
    o.push_str(&format!(
        "<code>{}</code>\n",
        html_escape(&mem_line.join(" · "))
    ));

    let rows: Vec<(String, f64)> = v
        .items("top_cpu")
        .iter()
        .take(4)
        .filter_map(|row| match row {
            J::Arr(parts) if parts.len() >= 2 => {
                let name = match &parts[0] {
                    J::Str(s) => s.clone(),
                    _ => return None,
                };
                let pct = match &parts[1] {
                    J::Num(x) => *x,
                    _ => 0.0,
                };
                if name.is_empty() {
                    None
                } else {
                    Some((name, pct))
                }
            }
            _ => None,
        })
        .collect();
    if !rows.is_empty() {
        let max = rows.iter().fold(1.0_f64, |m, r| m.max(r.1));
        o.push_str("\n<b>TOP</b>\n");
        for (name, pct) in &rows {
            let label = clip(name, 16);
            let pad = 16usize.saturating_sub(label.chars().count());
            o.push_str(&format!(
                "<code>{}{}</code> {} <b>{}</b> %\n",
                html_escape(&label),
                " ".repeat(pad),
                bar((pct / max) * 100.0, 8),
                num_text(Some(*pct))
            ));
        }
    }

    let mut conf: Vec<String> = Vec::new();
    if let Some(t) = n("config.temp_limit_c") {
        conf.push(format!("teplota {t:.0} °C"));
    }
    if let (Some(a), Some(b)) = (n("config.auto_enter_pct"), n("config.auto_exit_pct")) {
        conf.push(format!("auto {a:.0}/{b:.0} %"));
    }
    if let Some(w) = n("config.watchers") {
        conf.push(format!("watchers {}", num_text(Some(w))));
    }
    if let Some(i) = n("config.telemetry_interval_s") {
        conf.push(format!("heartbeat {} s", num_text(Some(i))));
    }
    if !conf.is_empty() {
        o.push_str(&format!(
            "\n⚙️ <code>{}</code>\n",
            html_escape(&conf.join(" · "))
        ));
    }
    if let Some(last) = v.text("last_action") {
        if !last.is_empty() {
            o.push_str(&format!("📝 {}\n", html_escape(&clip(&last, 180))));
        }
    }
    clip(&o, MAX_TEXT)
}

fn render(sample: &str) -> String {
    let Some(v) = parse_json(sample) else {
        return clip(sample, MAX_TEXT);
    };
    let g = |path: &str| v.text(path).unwrap_or_default();
    let n = |path: &str| v.num(path);
    let mut o = String::with_capacity(700);

    o.push_str(&format!(
        "🛠 system-optimizer {} · {} · ID {}\n",
        g("identity.so_version"),
        g("identity.hostname"),
        g("identity.machine_id")
    ));
    let mut head = stamp_local(n("ts").unwrap_or(0.0) as u64);
    if let Some(p) = v.text("perf.profile") {
        head.push_str(&format!(" · profil {p}"));
        if let Some(r) = v.text("perf.reason") {
            if !r.is_empty() {
                head.push_str(&format!(" ({})", clip(&r, 24)));
            }
        }
    }
    if let Some(a) = v.text("perf.auto") {
        if !a.is_empty() && a != "off" {
            head.push_str(&format!(" · auto {a}"));
        }
    }
    if let Some(u) = n("uptime_s") {
        head.push_str(&format!(" · běží {}", uptime_text(u)));
    }
    o.push_str(&head);
    o.push('\n');

    let mut cpu = format!(
        "CPU  {} % · {} MHz",
        num_text(n("perf.cpu_pct")),
        num_text(n("perf.freq_mhz"))
    );
    if let Some(t) = n("perf.temp_c") {
        cpu.push_str(&format!(" · {t:.0} °C"));
    }
    if let Some(gov) = v.text("perf.governor") {
        if !gov.is_empty() {
            cpu.push_str(&format!(" · {gov}"));
        }
    }
    if let Some(epp) = v.text("perf.epp") {
        if !epp.is_empty() {
            cpu.push_str(&format!("/{epp}"));
        }
    }
    o.push_str(&cpu);
    o.push('\n');

    let mut mem = format!("RAM  {} %", num_text(n("perf.mem_used_pct")));
    if let Some(psi) = n("perf.psi_mem") {
        mem.push_str(&format!(" · PSI mem {psi:.1}"));
    }
    if let Some(cores) = n("identity.cores") {
        mem.push_str(&format!(
            " · {}C/{}T",
            num_text(Some(cores)),
            num_text(n("identity.threads"))
        ));
    }
    if let Some(mb) = n("identity.mem_mb") {
        mem.push_str(&format!(" · {:.1} GB", mb / 1024.0));
    }
    o.push_str(&mem);
    o.push('\n');

    let cpu_model = g("identity.cpu");
    if !cpu_model.is_empty() {
        o.push_str(&format!("HW   {}\n", clip(&cpu_model, 64)));
    }
    let os = g("identity.os");
    if !os.is_empty() {
        o.push_str(&format!(
            "OS   {} · {}\n",
            clip(&os, 32),
            clip(&g("identity.kernel"), 32)
        ));
    }

    let top: Vec<String> = v
        .items("top_cpu")
        .iter()
        .take(4)
        .filter_map(|row| match row {
            J::Arr(parts) if parts.len() >= 2 => {
                let name = match &parts[0] {
                    J::Str(s) => s.clone(),
                    _ => String::new(),
                };
                let pct = match &parts[1] {
                    J::Num(x) => *x,
                    _ => 0.0,
                };
                if name.is_empty() {
                    None
                } else {
                    Some(format!("{} {} %", clip(&name, 18), num_text(Some(pct))))
                }
            }
            _ => None,
        })
        .collect();
    if !top.is_empty() {
        o.push_str(&format!("TOP  {}\n", top.join(" · ")));
    }

    let mut conf = Vec::new();
    if let Some(t) = n("config.temp_limit_c") {
        conf.push(format!("teplota {t:.0} °C"));
    }
    if let (Some(a), Some(b)) = (n("config.auto_enter_pct"), n("config.auto_exit_pct")) {
        conf.push(format!("auto {a:.0}/{b:.0} %"));
    }
    if let Some(w) = n("config.watchers") {
        conf.push(format!("watchers {}", num_text(Some(w))));
    }
    if let Some(i) = n("config.telemetry_interval_s") {
        conf.push(format!("heartbeat {} s", num_text(Some(i))));
    }
    if !conf.is_empty() {
        o.push_str(&format!("CONF {}\n", conf.join(" · ")));
    }

    if let Some(last) = v.text("last_action") {
        if !last.is_empty() {
            o.push_str(&format!("AKCE {}\n", clip(&last, 180)));
        }
    }
    clip(&o, MAX_TEXT)
}

fn pretty(json: &str) -> String {
    let mut out = String::with_capacity(json.len() + 32);
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    for c in json.chars() {
        if in_str {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
            }
            '{' | '[' => {
                depth += 1;
                out.push(c);
                out.push('\n');
                out.push_str(&"  ".repeat(depth));
            }
            '}' | ']' => {
                depth = depth.saturating_sub(1);
                out.push('\n');
                out.push_str(&"  ".repeat(depth));
                out.push(c);
            }
            ',' => {
                out.push(c);
                out.push('\n');
                out.push_str(&"  ".repeat(depth));
            }
            _ => out.push(c),
        }
    }
    out
}

/// Posledních `n` vzorků, jeden JSON na řádek.
pub fn tail(cfg: &Config, n: usize) -> Result<String, String> {
    let files = queue_files(cfg);
    if files.is_empty() {
        return Err("fronta je prázdná".to_string());
    }
    let take = n.max(1).min(files.len());
    let mut out = String::new();
    for file in files.iter().skip(files.len() - take) {
        if let Ok(text) = fs::read_to_string(file) {
            out.push_str(text.trim());
            out.push('\n');
        }
    }
    Ok(out)
}

/// Slije archiv do jednoho JSONL souboru.
pub fn export(cfg: &Config, path: &Path) -> Result<u64, String> {
    let mut files: Vec<PathBuf> = fs::read_dir(archive_dir(cfg))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    files.sort();
    let mut body = String::new();
    for file in files {
        if let Ok(text) = fs::read_to_string(&file) {
            body.push_str(&text);
            if !body.ends_with('\n') {
                body.push('\n');
            }
        }
    }
    if body.is_empty() {
        // Prázdný archiv není chyba: zapíšeme prázdný soubor a vrátíme 0 vzorků.
        fs::write(path, "").map_err(|e| format!("nelze zapsat {}: {e}", path.display()))?;
        return Ok(0);
    }
    fs::write(path, &body).map_err(|e| format!("nelze zapsat {}: {e}", path.display()))?;
    Ok(body.len() as u64)
}

/// Ověřovací zpráva; max jednou za minutu.
pub fn test_message(cfg: &Config) -> Result<String, String> {
    let path = state_path(cfg);
    let mut st = State::load(&path);
    let now = now_epoch();
    if let Some(last) = st.u64_of("last_test") {
        let gap = now.saturating_sub(last);
        if gap < TEST_GAP_S {
            return Err(format!(
                "test byl před {} s — další za {} s",
                gap,
                TEST_GAP_S - gap
            ));
        }
    }
    budget_allows(cfg, &st, now)?;
    let id = machine_id(cfg)?;
    let text = format!(
        "telemetrie: test OK · v{} · {}\n{} · {}",
        env!("CARGO_PKG_VERSION"),
        id,
        hostname(),
        os_pretty()
    );
    send_text(cfg, &mut st, &text, false).map_err(|e| match e {
        SendErr::Fatal(s) => {
            st.set("token_state", "unusable");
            s
        }
        SendErr::Retry(w, why) => {
            st.set("retry_after_until", now + w);
            format!("{why} · pauza {w} s")
        }
        SendErr::Transient(s) | SendErr::HtmlRejected(s) => s,
    })?;
    st.set("last_test", now);
    st.save(&path)?;
    Ok(format!("test odeslán · ID {id}"))
}

/// Jeden krok démona: vzorek do spoolu, případně odeslání.
///
/// Vrací text pro log jen když se něco stalo (žádné spamování každý tick).
pub fn tick(cfg: &Config) -> Option<String> {
    if !cfg.telemetry_enabled {
        return None;
    }
    let path = state_path(cfg);
    let mut st = State::load(&path);
    let now = now_epoch();
    let status = read_status(cfg);
    let id = machine_id(cfg).ok()?;
    let new_fp = status.as_ref().map(fingerprint).unwrap_or_default();
    let old_fp = st.get("fingerprint").unwrap_or("").to_string();
    let event = if old_fp.is_empty() || new_fp.is_empty() || old_fp == new_fp {
        None
    } else {
        Some(describe_change(&old_fp, &new_fp))
    };
    let last_sample = st.u64_of("last_sample").unwrap_or(0);
    let heartbeat_due = now.saturating_sub(last_sample) >= cfg.telemetry_interval_s;
    let mut msg: Option<String> = None;
    if event.is_some() || heartbeat_due {
        let gap = now.saturating_sub(st.u64_of("last_send").unwrap_or(0));
        let quiet = gap >= cfg.telemetry_event_min_gap_s;
        let sample = build_sample(
            cfg,
            &id,
            status.as_ref(),
            event.as_deref().filter(|_| quiet),
            cfg.telemetry_include_processes,
            cfg.telemetry_include_config,
        );
        let sample = fit(sample, cfg, &id, status.as_ref(), event.as_deref());
        if let Err(e) = enqueue(cfg, &sample) {
            st.set("last_error", e);
            let _ = st.save(&path);
            return Some("telemetrie: spool selhal".to_string());
        }
        st.set("last_sample", now);
        if !new_fp.is_empty() {
            st.set("fingerprint", new_fp.clone());
        }
        if quiet {
            let report = flush_with(cfg, &mut st);
            if report.sent > 0 {
                msg = Some(match &event {
                    Some(ev) => format!("telemetrie: odesláno ({ev})"),
                    None => "telemetrie: odeslán heartbeat".to_string(),
                });
            } else if !report.reason.is_empty() {
                msg = Some(format!("telemetrie: {}", report.reason));
            }
        }
        let _ = prune(cfg);
        let _ = compact_archive(cfg);
    }
    let _ = st.save(&path);
    msg
}

/// Zmenší vzorek pod limit zprávy: nejdřív zahodí config, pak top procesy.
fn fit(
    mut sample: String,
    cfg: &Config,
    id: &str,
    status: Option<&J>,
    event: Option<&str>,
) -> String {
    if sample.len() <= MAX_TEXT {
        return sample;
    }
    sample = build_sample(
        cfg,
        id,
        status,
        event,
        cfg.telemetry_include_processes,
        false,
    );
    if sample.len() <= MAX_TEXT {
        return sample;
    }
    build_sample(cfg, id, status, event, false, false)
}

fn flush_with(cfg: &Config, st: &mut State) -> FlushReport {
    let now = now_epoch();
    let mut report = FlushReport::default();
    if let Err(reason) = budget_allows(cfg, st, now) {
        report.reason = reason;
        report.skipped = pending(cfg);
        return report;
    }
    for file in queue_files(cfg) {
        let sample = match fs::read_to_string(&file) {
            Ok(s) => s.trim().to_string(),
            Err(_) => continue,
        };
        match send_text(cfg, st, &sample, false) {
            Ok(()) => {
                report.sent += 1;
                let _ = archive(cfg, &sample);
                let _ = fs::remove_file(&file);
                st.set("last_send", now_epoch());
                st.set("token_state", "ok");
                st.map.remove("last_error");
            }
            Err(SendErr::Retry(wait, why)) => {
                st.set("retry_after_until", now_epoch() + wait);
                st.set("last_error", format!("{why} · pauza {wait} s"));
                report.reason = format!("{why} · pauza {wait} s");
                report.failed += 1;
                break;
            }
            Err(SendErr::Fatal(reason)) => {
                st.set("token_state", "unusable");
                st.set("last_error", reason.clone());
                report.reason = reason;
                report.failed += 1;
                break;
            }
            Err(SendErr::Transient(reason)) | Err(SendErr::HtmlRejected(reason)) => {
                st.set("last_error", reason.clone());
                report.reason = reason;
                report.failed += 1;
                break;
            }
        }
    }
    report
}

/// Kritický alert mimo spool: sdílí token, rozpočet i pauzy s telemetrií.
/// Text je volající již bezpečně sestavený (žádné raw logy) a oříznutý na MAX_TEXT.
pub fn send_critical(cfg: &Config, text: &str) -> Result<bool, String> {
    if !cfg.telemetry_enabled {
        return Ok(false);
    }
    let path = state_path(cfg);
    if let Some(dir) = path.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let mut st = State::load(&path);
    let now = now_epoch();
    budget_allows(cfg, &st, now)?;
    let bound: String = text.chars().take(MAX_TEXT).collect();
    match send_text(cfg, &mut st, &bound, false) {
        Ok(()) => {
            st.set("last_send", now_epoch());
            st.set("token_state", "ok");
            st.map.remove("last_error");
            let _ = st.save(&path);
            Ok(true)
        }
        Err(SendErr::Retry(wait, why)) => {
            st.set("retry_after_until", now_epoch() + wait);
            st.set("last_error", format!("{why} · pauza {wait} s"));
            let _ = st.save(&path);
            Err(why)
        }
        Err(SendErr::Fatal(reason)) => {
            st.set("token_state", "unusable");
            st.set("last_error", reason.clone());
            let _ = st.save(&path);
            Err(reason)
        }
        Err(SendErr::Transient(reason)) | Err(SendErr::HtmlRejected(reason)) => {
            st.set("last_error", reason.clone());
            let _ = st.save(&path);
            Err(reason)
        }
    }
}

/// Výsledek odeslání fronty.
#[derive(Debug, Default, Clone)]
pub struct FlushReport {
    pub sent: usize,
    pub failed: usize,
    pub skipped: usize,
    pub reason: String,
}

// ---------------------------------------------------------------------------
// CLI (`so telemetry …`) — obsluha je tady, bash jen předává argumenty.
// ---------------------------------------------------------------------------

const CLI_HELP: &str = "\
so telemetry                 stav: zapnuto/vypnuto, ID stroje, fronta, budget
so telemetry show            poslední vzorek (to, co by šlo do Telegramu)
so telemetry tail [N]        posledních N vzorků z archivu (default 1)
so telemetry flush           odeslat frontu hned (respektuje budget)
so telemetry test            zkušební zpráva (max 1× za minutu)
so telemetry export [CESTA]  vypsat archiv do JSONL (default data-export.jsonl)
so telemetry id [--regen]    4místné ID stroje; --regen vygeneruje nové
so telemetry seal [--from SOUBOR] [--force]
                             napečetí token z token_file (nebo z --from)
so telemetry unseal --check  ověří, že napečetěný token patří tomuto stroji
so telemetry on|off          zapne/vypne telemetrii v configu (dělá bash)";

/// Obsluha `so telemetry …`; vrací se jen při chybě (exit 1).
pub fn cli(cfg: &Config, args: &[String]) {
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("status");
    let rest = if args.is_empty() {
        &args[0..0]
    } else {
        &args[1..]
    };
    let flag = |name: &str| rest.iter().any(|a| a == name);
    let value = |name: &str| -> Option<String> {
        rest.iter()
            .position(|a| a == name)
            .and_then(|i| rest.get(i + 1))
            .cloned()
    };
    match cmd {
        "status" => {
            for (k, v) in status_lines(cfg) {
                println!("{k:<16} {v}");
            }
            if !cfg.telemetry_enabled {
                println!("zapnuto         ne — `so telemetry on` (nebo [telemetry] enabled = 1)");
            }
        }
        "show" => match show_newest(cfg) {
            Ok(text) => println!("{text}"),
            Err(e) => fail(&e),
        },
        "tail" => {
            let n = rest
                .first()
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(1);
            match tail(cfg, n) {
                Ok(text) => println!("{text}"),
                Err(e) => fail(&e),
            }
        }
        "flush" => {
            let r = flush(cfg);
            println!(
                "odesláno {} · selhalo {} · čeká {}",
                r.sent, r.failed, r.skipped
            );
            if !r.reason.is_empty() {
                println!("poznámka: {}", r.reason);
            }
        }
        "test" => match test_message(cfg) {
            Ok(text) => println!("{text}"),
            Err(e) => fail(&e),
        },
        "export" => {
            let path = value("--to")
                .or_else(|| rest.first().filter(|s| !s.starts_with('-')).cloned())
                .map(PathBuf::from)
                .unwrap_or_else(|| cfg.telemetry_queue_dir.join("data-export.jsonl"));
            match export(cfg, &path) {
                Ok(n) => println!("exports: {n} vzorků → {}", path.display()),
                Err(e) => fail(&e),
            }
        }
        "id" => {
            let res = if flag("--regen") {
                regen_machine_id(cfg)
            } else {
                machine_id(cfg)
            };
            match res {
                Ok(id) => println!("{id}"),
                Err(e) => fail(&e),
            }
        }
        "seal" => {
            let from = value("--from").map(PathBuf::from).unwrap_or_default();
            match seal_token(cfg, &from, flag("--force")) {
                Ok(text) => println!("{text}"),
                Err(e) => fail(&e),
            }
        }
        "unseal" => {
            if !flag("--check") {
                eprintln!("použij `so telemetry unseal --check` (token se nikdy nezobrazuje)");
                std::process::exit(2);
            }
            match unseal_check(cfg) {
                Ok(text) => println!("{text}"),
                Err(e) => fail(&e),
            }
        }
        "help" | "-h" | "--help" => println!("{CLI_HELP}"),
        other => {
            eprintln!("neznámý příkaz: {other}\n\n{CLI_HELP}");
            std::process::exit(2);
        }
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("telemetrie: {msg}");
    std::process::exit(1);
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_date_formats_known_days() {
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(19_723), "2024-01-01");
        assert_eq!(civil_date(20_801), "2026-12-14");
    }

    use super::*;

    #[test]
    fn json_parses_nested_status() {
        let text = r#"{"profile":{"effective":"performance","reason":"drží: steam"},
            "auto":{"state":"active","ema_cpu":72.5},"cpu":{"pct":68,"temp_c":72.0},
            "top_cpu":[["steam",31.5],["bash",2]],"actions":[{"ts":1,"msg":"profil: performance"}]}"#;
        let v = parse_json(text).expect("json");
        assert_eq!(v.text("profile.effective").unwrap(), "performance");
        assert_eq!(v.num("auto.ema_cpu"), Some(72.5));
        assert_eq!(v.items("top_cpu").len(), 2);
        assert_eq!(v.text("top_cpu"), None);
        assert_eq!(
            v.items("actions")[0].text("msg").unwrap(),
            "profil: performance"
        );
    }

    #[test]
    fn json_survives_truncated_input() {
        assert!(parse_json("{\"profile\":{\"effective\":").is_none());
        assert!(parse_json("").is_none());
    }

    #[test]
    fn urlencode_keeps_only_safe_chars() {
        assert_eq!(urlencode("a b&c"), "a%20b%26c");
        assert_eq!(urlencode("ok-1_2.3~"), "ok-1_2.3~");
    }

    #[test]
    fn sealed_blob_roundtrip_and_foreign_machine_fails() {
        let tmp = std::env::temp_dir().join(format!("so-tel-test-{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp);
        let mut cfg = Config::defaults(PathBuf::from("/tmp"));
        cfg.telemetry_queue_dir = tmp.join("state");
        cfg.telemetry_sealed_file = tmp.join("telemetry.sealed");
        let src = tmp.join("telemetry.env");
        let env_body = format!("{}123:abc\nTELEGRAM_CHAT_ID=42\n", TOKEN_KEY);
        write_secret(&src, &env_body).unwrap();
        seal_token(&cfg, &src, false).expect("seal");
        let (token, chat) = unseal(&cfg).expect("unseal");
        assert_eq!(token, "123:abc");
        assert_eq!(chat, "42");
        // jiné ID stroje = blob se nerozšifruje
        fs::write(cfg.telemetry_queue_dir.join("machine.id"), "9999").unwrap();
        assert!(unseal(&cfg).is_err());
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn machine_id_is_four_digits_and_stable() {
        let tmp = std::env::temp_dir().join(format!("so-tel-id-{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp);
        let mut cfg = Config::defaults(PathBuf::from("/tmp"));
        cfg.telemetry_queue_dir = tmp.clone();
        let a = machine_id(&cfg).expect("id");
        let b = machine_id(&cfg).expect("id");
        assert_eq!(a, b);
        assert!(valid_id(&a), "id {a} není 4místné");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn describe_change_names_the_fields() {
        let out = describe_change("normal|idle|0|0", "performance|active|1|0");
        assert!(out.contains("profil normal→performance"));
        assert!(out.contains("teplota 0→1"));
    }

    #[test]
    fn sample_is_small_and_carries_identity() {
        let cfg = Config::defaults(PathBuf::from("/tmp"));
        let status =
            parse_json(r#"{"profile":{"effective":"normal","reason":"x"},"cpu":{"pct":5}}"#)
                .unwrap();
        let sample = build_sample(&cfg, "0042", Some(&status), None, true, true);
        assert!(sample.len() < MAX_TEXT);
        assert!(sample.contains("\"machine_id\":\"0042\""));
        assert!(sample.contains("\"perf\":"));
    }

    #[test]
    fn fit_drops_detail_before_identity() {
        let cfg = Config::defaults(PathBuf::from("/tmp"));
        let status = parse_json(r#"{"profile":{"effective":"normal"},"cpu":{"pct":5}}"#).unwrap();
        let mut huge = String::new();
        for _ in 0..4000 {
            huge.push('x');
        }
        let fitted = fit(huge, &cfg, "0042", Some(&status), None);
        assert!(fitted.len() < 2048);
        assert!(fitted.contains("machine_id"));
    }

    #[test]
    fn permission_gate_rejects_loose_files() {
        let tmp = std::env::temp_dir().join(format!("so-tel-perm-{}", std::process::id()));
        let _ = fs::create_dir_all(&tmp);
        let loose = tmp.join("telemetry.env");
        let loose_body = format!("{}1:2\nTELEGRAM_CHAT_ID=3\n", TOKEN_KEY);
        fs::write(&loose, &loose_body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&loose, fs::Permissions::from_mode(0o644));
            assert!(!is_owner_private(&loose));
            let _ = fs::set_permissions(&loose, fs::Permissions::from_mode(0o600));
        }
        assert!(is_owner_private(&loose));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn render_turns_a_sample_into_readable_lines() {
        let sample = r#"{"ts":1797247711,"identity":{"machine_id":"7571","hostname":"Enigma",
            "os":"Kali GNU/Linux Rolling","kernel":"7.2.15+kali-amd64","arch":"x86_64",
            "cpu":"Intel(R) Core(TM) i5-8350U CPU @ 1.70GHz","cores":4,"threads":8,
            "mem_mb":15839,"so_version":"4.5.3"},
            "perf":{"profile":"eco","reason":"baterie","auto":"idle","ema_cpu":13.6,"ema_thread":0,
            "cpu_pct":34.1,"freq_mhz":800,"temp_c":46,"governor":"powersave","epp":"power",
            "mem_used_pct":96.5,"psi_mem":3.5,"load1":null},"uptime_s":7200,
            "top_cpu":[["python x2",84.6],["qterminal",23.9],["Xorg",14.7]],
            "last_action":"RAM optimizer: málo volné paměti",
            "config":{"temp_limit_c":85,"auto_enter_pct":70,"auto_exit_pct":40,
            "interval_s":0.5,"telemetry_interval_s":300,"watchers":4}}"#;
        let text = render(sample);
        assert!(
            text.starts_with("🛠 system-optimizer 4.5.3 · Enigma · ID 7571"),
            "{text}"
        );
        assert!(text.contains("profil eco (baterie)"), "{text}");
        assert!(text.contains("běží 2 h 0 m"), "{text}");
        assert!(
            text.contains("CPU  34.1 % · 800 MHz · 46 °C · powersave/power"),
            "{text}"
        );
        assert!(
            text.contains("RAM  96.5 % · PSI mem 3.5 · 4C/8T · 15.5 GB"),
            "{text}"
        );
        assert!(
            text.contains("TOP  python x2 84.6 % · qterminal 23.9 % · Xorg 14.7 %"),
            "{text}"
        );
        assert!(
            text.contains("CONF teplota 85 °C · auto 70/40 % · watchers 4 · heartbeat 300 s"),
            "{text}"
        );
        assert!(text.contains("AKCE RAM optimizer"), "{text}");
        assert!(text.chars().count() <= MAX_TEXT);
        println!("{text}");
    }

    #[test]
    fn bars_sparklines_and_html_rendering() {
        assert_eq!(bar(0.0, 4), "░░░░");
        assert_eq!(bar(100.0, 4), "████");
        assert_eq!(bar(50.0, 4), "██░░");
        assert_eq!(bar(140.0, 3), "███");
        assert_eq!(spark(&[0.0, 100.0]), "▁█");
        assert_eq!(spark(&[50.0]).chars().count(), 1);
        assert_eq!(temp_face(50.0), "🟢");
        assert_eq!(temp_face(70.0), "🟡");
        assert_eq!(temp_face(90.0), "🔴");
        assert_eq!(html_escape("a<b>&c"), "a&lt;b&gt;&amp;c");

        let sample = r#"{"identity":{"machine_id":"7571","hostname":"Enigma","so_version":"4.7.0",
            "mem_mb":15839},"perf":{"profile":"performance","reason":"drží: steam","auto":"active",
            "cpu_pct":68,"freq_mhz":2400,"temp_c":72,"pkg_w":35,"governor":"powersave",
            "epp":"balance_performance","mem_used_pct":62,"psi_mem":1.5,"load1":2.1},
            "ts":1797248684,"uptime_s":11520,
            "top_cpu":[["steam",31.5],["bash",2.0]],
            "last_action":"profil: performance (drží: steam)",
            "config":{"temp_limit_c":85,"auto_enter_pct":70,"auto_exit_pct":40,
            "telemetry_interval_s":300,"watchers":12}}"#;
        let text = render_html(sample, &[10.0, 40.0, 68.0]);
        assert!(text.contains("<b>Enigma</b>"), "{text}");
        assert!(
            text.contains("⚙️ <b>performance</b> — drží: steam"),
            "{text}"
        );
        assert!(text.contains("auto <b>active</b>"), "{text}");
        assert!(text.contains("████████░░░░"), "{text}");
        assert!(text.contains("🟡"), "{text}");
        assert!(text.contains("📈 <code>"), "{text}");
        assert!(text.contains("<b>TOP</b>"), "{text}");
        assert!(text.contains("heartbeat 300 s"), "{text}");
        assert!(text.chars().count() <= MAX_TEXT);
        println!("{text}");
    }

    #[test]
    fn compact_archive_gzips_old_parts() {
        let root = std::env::temp_dir().join(format!("so-telemetry-gz-{}", std::process::id()));
        let dir = root.join("archive");
        fs::create_dir_all(&dir).unwrap();
        let mut cfg = Config::defaults(PathBuf::from("/tmp"));
        cfg.telemetry_queue_dir = root.clone();
        let old = dir.join("2020-01-01.jsonl");
        fs::write(&old, "{\"a\":1}\n{\"a\":2}\n").unwrap();
        let today = dir.join(format!("{}.jsonl", civil_date(now_epoch() / 86_400)));
        fs::write(&today, "{\"b\":1}\n").unwrap();

        let packed = compact_archive(&cfg);
        assert_eq!(packed, 1, "jen starý archiv se balí");
        assert!(!old.exists(), "starý .jsonl má zmizet");
        assert!(
            dir.join("2020-01-01-01.jsonl.gz").exists(),
            "má vzniknout .gz"
        );
        assert!(today.exists(), "dnešní malý soubor zůstává čitelný");

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn budget_left_counts_the_window() {
        let mut cfg = Config::defaults(PathBuf::from("/tmp"));
        cfg.telemetry_max_sends_per_hour = 30;
        cfg.telemetry_max_sends_per_day = 400;
        let mut st = State::default();
        let now = 1_000_000u64;
        assert_eq!(budget_left(&cfg, &st, now), 30);
        st.set("hour_window", now);
        st.set("hour_count", 29u64);
        st.set("day_window", now);
        st.set("day_count", 399u64);
        assert_eq!(budget_left(&cfg, &st, now), 1);
        st.set("hour_count", 30u64);
        assert_eq!(budget_left(&cfg, &st, now), 0);
        // nová hodina rozpočet nezvýší, dokud denní okno drží 399 odeslání
        assert_eq!(budget_left(&cfg, &st, now + 3_601), 1);
        // nový den = plný rozpočet
        assert_eq!(budget_left(&cfg, &st, now + 86_401), 30);
    }
}
