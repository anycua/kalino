//! Which proxy a request goes through, decided as Python's urllib decides it: the environment's when any `*_proxy`
//! variable is set (http_proxy, https_proxy, no_proxy, the lowercase one first), else the system's own settings: a
//! Mac's network settings (SystemConfiguration, with the hosts and addresses they leave out), Windows' Internet
//! settings in the registry (ProxyEnable, ProxyServer, ProxyOverride). Linux has none beyond the environment. Most
//! users reach the internet through what the system says, set once in its settings, and never in a terminal.
//!
//! What differs by system is in one place, system() below: where the settings are read from. How they are read (which
//! scheme goes where, which host is left out) is plain code, the same everywhere, and tested everywhere.

use std::collections::HashMap;
#[cfg(test)]
use std::sync::Mutex;

/// The proxies to use, by scheme ("http", "https"), and which hosts go past them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Proxies {
    pub by_scheme: HashMap<String, String>,
    pub past: Past,
}

/// How hosts are left out: by no_proxy, by a Mac's exceptions, by Windows' override list, or not at all.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Past {
    #[default]
    None,
    Environment(Option<String>),
    Mac { exclude_simple: bool, exceptions: Vec<String> },
    Windows(String),
}

impl Proxies {
    /// The proxy for a URL of this scheme, "" for none.
    pub fn of(&self, scheme: &str) -> String {
        self.by_scheme.get(scheme).cloned().unwrap_or_default()
    }

    /// Whether the host at this netloc (host, and port when it has one) goes past the proxy.
    pub fn passes(&self, netloc: &str) -> bool {
        match &self.past {
            Past::None => false,
            Past::Environment(no) => no.as_deref().is_some_and(|no| no_proxy(netloc, no)),
            Past::Mac { exclude_simple, exceptions } => mac_leaves_out(netloc, *exclude_simple, exceptions),
            Past::Windows(override_list) => windows_leaves_out(netloc, override_list),
        }
    }
}

/// The proxies as they stand: the environment's, else the system's.
pub fn current() -> Proxies {
    #[cfg(test)]
    if let Some(vars) = TEST_ENVIRONMENT.lock().unwrap_or_else(|e| e.into_inner()).clone() {
        return environment(&vars, false).unwrap_or_default();
    }
    let vars: Vec<(String, String)> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    environment(&vars, std::env::var_os("REQUEST_METHOD").is_some()).unwrap_or_else(system)
}

/// The environment's variables the tests give in place of the process's (which every test running at once shares).
#[cfg(test)]
pub(crate) static TEST_ENVIRONMENT: Mutex<Option<Vec<(String, String)>>> = Mutex::new(None);

// ---------------------------------------------------------------------------------------------- the environment

/// The proxies the environment names: each `<scheme>_proxy` variable's value under its scheme ("no" for no_proxy),
/// the lowercase variable before any other case; None when it names none (and the system's count). A web server
/// may set HTTP_PROXY from what its client sent (`cgi`): that one is not taken.
pub fn environment(vars: &[(String, String)], cgi: bool) -> Option<Proxies> {
    let mut out = HashMap::new();
    let named = |k: &str| k.len() > 5 && k.as_bytes()[k.len() - 6] == b'_' && k[k.len() - 5..].eq_ignore_ascii_case("proxy");
    for (k, v) in vars.iter().filter(|(k, _)| named(k)) {
        if !v.is_empty() {
            out.insert(k[..k.len() - 6].to_lowercase(), v.clone());
        }
    }
    if cgi {
        out.remove("http");
    }
    for (k, v) in vars.iter().filter(|(k, _)| named(k) && k.ends_with("_proxy")) {
        let name = k[..k.len() - 6].to_lowercase();
        if v.is_empty() {
            out.remove(&name);
        } else {
            out.insert(name, v.clone());
        }
    }
    if out.is_empty() {
        return None;
    }
    let no = out.get("no").cloned();
    Some(Proxies { by_scheme: out, past: Past::Environment(no) })
}

/// The host and the port of a netloc, the port when it is digits after the last colon (or none at all).
fn host_only(netloc: &str) -> &str {
    match netloc.rsplit_once(':') {
        Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => h,
        _ => netloc,
    }
}

/// Whether no_proxy leaves this host (and port) out: one of its names, a name it ends in, or "*".
fn no_proxy(netloc: &str, no: &str) -> bool {
    if no == "*" {
        return true;
    }
    let host = netloc.to_lowercase();
    let only = host_only(&host);
    no.split(',').map(|n| n.trim().trim_start_matches('.').to_lowercase()).filter(|n| !n.is_empty()).any(|name| {
        let dotted = format!(".{name}");
        only == name || host == name || only.ends_with(&dotted) || host.ends_with(&dotted)
    })
}

/// A shell pattern's match of the whole name (Python's fnmatch): * any run, ? any one, [..] one of a set (! or ^ for
/// none of it); `fold` matches whatever the case, as on Windows.
pub fn fnmatch(name: &str, pattern: &str, fold: bool) -> bool {
    let (name, pattern) = if fold { (name.to_lowercase(), pattern.to_lowercase()) } else { (name.into(), pattern.into()) };
    let (n, p): (Vec<char>, Vec<char>) = (name.chars().collect(), pattern.chars().collect());
    fn at(n: &[char], p: &[char]) -> bool {
        match p.first() {
            None => n.is_empty(),
            Some('*') => (0..=n.len()).any(|k| at(&n[k..], &p[1..])),
            Some('?') => !n.is_empty() && at(&n[1..], &p[1..]),
            Some('[') => {
                let mut j = 1;
                let negate = matches!(p.get(1), Some('!' | '^'));
                if negate {
                    j += 1;
                }
                if p.get(j) == Some(&']') {
                    j += 1;
                }
                while j < p.len() && p[j] != ']' {
                    j += 1;
                }
                if j >= p.len() {                       // no end: a [ as it is
                    return n.first() == Some(&'[') && at(&n[1..], &p[1..]);
                }
                let Some(&c) = n.first() else { return false };
                let set = &p[if negate { 2 } else { 1 }..j];
                let mut hit = false;
                let mut k = 0;
                while k < set.len() {
                    if k + 2 < set.len() && set[k + 1] == '-' {
                        hit |= set[k] <= c && c <= set[k + 2];
                        k += 3;
                    } else {
                        hit |= set[k] == c;
                        k += 1;
                    }
                }
                hit != negate && at(&n[1..], &p[j + 1..])
            }
            Some(&c) => n.first() == Some(&c) && at(&n[1..], &p[1..]),
        }
    }
    at(&n, &p)
}

// ------------------------------------------------------------------------------------------------------ a Mac

/// A Mac's proxy for a scheme, from its host and port settings, as Python's _scproxy writes it ("http://host:port",
/// "http://host" when no port is set) but where that goes wrong: a host left empty is no proxy (it writes
/// "http://:8080"), a port of 0 or past 65535 is taken for none set (port 80 then), and an IPv6 host goes in brackets
/// (it writes "http://::1:8080", whose colons are read as a port's).
pub fn mac_proxy(host: &str, port: Option<i32>) -> Option<String> {
    let host = host.trim();
    if host.is_empty() {
        return None;
    }
    let host = if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host.to_string() };
    Some(match port.filter(|p| (1..=65535).contains(p)) {
        Some(p) => format!("http://{host}:{p}"),
        None => format!("http://{host}"),
    })
}

/// Whether a Mac's settings leave this host out: a name without a dot when simple names are excluded, an address in
/// one of the exceptions' blocks (169.254/16, 10.1), or a name one of them matches (*.local).
pub fn mac_leaves_out(netloc: &str, exclude_simple: bool, exceptions: &[String]) -> bool {
    if !netloc.contains('.') && exclude_simple {
        return true;
    }
    let ip = host_only(netloc).parse::<std::net::Ipv4Addr>().ok().map(|a| u32::from(a) as u128);
    for value in exceptions.iter().filter(|v| !v.is_empty()) {
        match (block(value), ip) {
            (Some((parts, mask)), Some(ip)) => {
                let mask = mask.unwrap_or(8 * parts.len() as u128);
                if mask > 32 {
                    continue;                           // the system ignores a prefix that cannot be
                }
                let mut four = parts.clone();
                four.resize(4, 0);
                let base = four[..4].iter().fold(0u128, |acc, p| (acc << 8) | p);
                let shift = (32 - mask) as u32;
                if ip >> shift == base >> shift {
                    return true;
                }
            }
            _ if fnmatch(netloc, value, false) => return true,
            _ => {}
        }
    }
    false
}

/// The block an exception starts with, as numbers and the length of its prefix when it gives one: "169.254/16",
/// "10.1"; None when it starts with no number.
fn block(value: &str) -> Option<(Vec<u128>, Option<u128>)> {
    let b = value.as_bytes();
    let digits = |from: usize| b[from.min(b.len())..].iter().take_while(|c| c.is_ascii_digit()).count();
    let first = digits(0);
    if first == 0 {
        return None;
    }
    let mut parts = vec![value[..first].parse::<u128>().unwrap_or(u128::MAX >> 64)];
    let mut i = first;
    while b.get(i) == Some(&b'.') && digits(i + 1) > 0 {
        let d = digits(i + 1);
        parts.push(value[i + 1..i + 1 + d].parse::<u128>().unwrap_or(u128::MAX >> 64));
        i += 1 + d;
    }
    let mask = match (b.get(i), digits(i + 1)) {
        (Some(b'/'), d) if d > 0 => Some(value[i + 1..i + 1 + d].parse::<u128>().unwrap_or(u128::MAX)),
        _ => None,
    };
    Some((parts, mask))
}

// ---------------------------------------------------------------------------------------------------- Windows

/// The proxies Windows' Internet settings name: ProxyServer for every scheme ("host:port") or each its own
/// ("http=host:port;https=host:port"), as HTTP proxies unless they say otherwise; a SOCKS one, for HTTP and HTTPS
/// when they have none. Nothing when ProxyEnable is off. A scheme given no address has no proxy: ProxyEnable with an
/// empty ProxyServer is how a setup script (PAC) alone is set, which urllib would make "http://" of, a proxy at no
/// address that every request fails at.
pub fn windows_proxies(enable: bool, server: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if !enable {
        return out;
    }
    let server = if !server.contains('=') && !server.contains(';') {
        format!("http={server};https={server};ftp={server}")
    } else {
        server.to_string()
    };
    for p in server.split(';') {
        let Some((protocol, address)) = p.split_once('=') else { break };
        if address.trim().is_empty() {
            continue;
        }
        let typed = address.split_once("://").is_some_and(|(t, _)| !t.is_empty() && !t.contains(['/', ':']));
        let address = match (typed, protocol) {
            (false, "http" | "https" | "ftp") => format!("http://{address}"),
            (false, "socks") => format!("socks://{address}"),
            _ => address.to_string(),
        };
        out.insert(protocol.to_string(), address);
    }
    if let Some(socks) = out.get("socks").filter(|s| !s.is_empty()).cloned() {
        let socks = match socks.strip_prefix("socks://") {
            Some(rest) => format!("socks4://{rest}"),
            None => socks,
        };
        for scheme in ["http", "https"] {
            if out.get(scheme).is_none_or(|v| v.is_empty()) {
                out.insert(scheme.into(), socks.clone());
            }
        }
    }
    out
}

/// Whether Windows' override list leaves this host out: <local> for a name without a dot, or a pattern it matches,
/// whatever the case.
pub fn windows_leaves_out(netloc: &str, override_list: &str) -> bool {
    let host = host_only(netloc);
    override_list.split(';').map(str::trim).any(|test| match test {
        "<local>" => !host.contains('.'),
        _ => fnmatch(host, test, true),
    })
}

// ------------------------------------------------------------------------------------- where each system keeps them

/// The system's own settings: a Mac's, Windows', or none.
#[cfg(target_os = "macos")]
fn system() -> Proxies {
    mac::settings()
}

#[cfg(windows)]
fn system() -> Proxies {
    win::settings()
}

#[cfg(not(any(target_os = "macos", windows)))]
fn system() -> Proxies {
    Proxies::default()
}

/// A Mac's proxy settings, as SystemConfiguration gives them (the dictionary Python's _scproxy reads).
#[cfg(target_os = "macos")]
mod mac {
    use super::{Past, Proxies};
    use std::collections::HashMap;
    use std::ffi::{c_char, c_void};

    type Ref = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
        fn CFNumberGetValue(number: Ref, kind: isize, value: *mut c_void) -> u8;
        fn CFStringGetLength(s: Ref) -> isize;
        fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
        fn CFStringGetCString(s: Ref, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
        fn CFArrayGetCount(array: Ref) -> isize;
        fn CFArrayGetValueAtIndex(array: Ref, at: isize) -> Ref;
        fn CFGetTypeID(any: Ref) -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFNumberGetTypeID() -> usize;
        fn CFArrayGetTypeID() -> usize;
        fn CFRelease(any: Ref);
    }

    #[link(name = "SystemConfiguration", kind = "framework")]
    extern "C" {
        fn SCDynamicStoreCopyProxies(store: Ref) -> Ref;
        static kSCPropNetProxiesHTTPEnable: Ref;
        static kSCPropNetProxiesHTTPProxy: Ref;
        static kSCPropNetProxiesHTTPPort: Ref;
        static kSCPropNetProxiesHTTPSEnable: Ref;
        static kSCPropNetProxiesHTTPSProxy: Ref;
        static kSCPropNetProxiesHTTPSPort: Ref;
        static kSCPropNetProxiesExceptionsList: Ref;
        static kSCPropNetProxiesExcludeSimpleHostnames: Ref;
    }

    const SINT32: isize = 3;                    // kCFNumberSInt32Type
    const UTF8: u32 = 0x0800_0100;              // kCFStringEncodingUTF8

    unsafe fn number(v: Ref) -> Option<i32> {
        if v.is_null() || CFGetTypeID(v) != CFNumberGetTypeID() {
            return None;
        }
        let mut out = 0i32;
        (CFNumberGetValue(v, SINT32, &mut out as *mut i32 as *mut c_void) != 0).then_some(out)
    }

    unsafe fn text(v: Ref) -> Option<String> {
        if v.is_null() || CFGetTypeID(v) != CFStringGetTypeID() {
            return None;
        }
        let size = CFStringGetMaximumSizeForEncoding(CFStringGetLength(v), UTF8) + 1;
        let mut buf = vec![0u8; size.max(1) as usize];
        if CFStringGetCString(v, buf.as_mut_ptr() as *mut c_char, size, UTF8) == 0 {
            return None;
        }
        let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        Some(String::from_utf8_lossy(&buf[..end]).into_owned())
    }

    pub fn settings() -> Proxies {
        unsafe {
            let all = SCDynamicStoreCopyProxies(std::ptr::null());
            if all.is_null() {
                return Proxies::default();
            }
            let get = |key: Ref| CFDictionaryGetValue(all, key);
            let mut by_scheme = HashMap::new();
            for (scheme, on, host, port) in [
                ("http", kSCPropNetProxiesHTTPEnable, kSCPropNetProxiesHTTPProxy, kSCPropNetProxiesHTTPPort),
                ("https", kSCPropNetProxiesHTTPSEnable, kSCPropNetProxiesHTTPSProxy, kSCPropNetProxiesHTTPSPort)] {
                if number(get(on)).unwrap_or(0) == 0 {
                    continue;
                }
                if let Some(address) = text(get(host)).and_then(|h| super::mac_proxy(&h, number(get(port)))) {
                    by_scheme.insert(scheme.to_string(), address);
                }
            }
            let exclude_simple = number(get(kSCPropNetProxiesExcludeSimpleHostnames)).unwrap_or(0) != 0;
            let list = get(kSCPropNetProxiesExceptionsList);
            let mut exceptions = Vec::new();
            if !list.is_null() && CFGetTypeID(list) == CFArrayGetTypeID() {
                for at in 0..CFArrayGetCount(list) {
                    exceptions.push(text(CFArrayGetValueAtIndex(list, at)).unwrap_or_default());
                }
            }
            CFRelease(all);
            Proxies { by_scheme, past: Past::Mac { exclude_simple, exceptions } }
        }
    }
}

/// Windows' Internet settings, as the registry keeps them for the user.
#[cfg(windows)]
mod win {
    use super::{windows_proxies, Past, Proxies};
    use std::ffi::c_void;

    type Key = *mut c_void;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(key: Key, sub: *const u16, options: u32, access: u32, out: *mut Key) -> i32;
        fn RegQueryValueExW(key: Key, name: *const u16, reserved: *mut u32, kind: *mut u32, data: *mut u8, size: *mut u32) -> i32;
        fn RegCloseKey(key: Key) -> i32;
    }

    const CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;     // HKEY_CURRENT_USER
    const READ: u32 = 0x20019;                                       // KEY_READ
    const TEXT: u32 = 1;                                             // REG_SZ
    const MORE_TEXT: u32 = 2;                                        // REG_EXPAND_SZ
    const NUMBER: u32 = 4;                                           // REG_DWORD

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// A value: a number as its digits, text as it is; None when it is not there.
    unsafe fn value(key: Key, name: &str) -> Option<String> {
        let name = wide(name);
        let (mut kind, mut size) = (0u32, 0u32);
        if RegQueryValueExW(key, name.as_ptr(), std::ptr::null_mut(), &mut kind, std::ptr::null_mut(), &mut size) != 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize + 2];
        if RegQueryValueExW(key, name.as_ptr(), std::ptr::null_mut(), &mut kind, data.as_mut_ptr(), &mut size) != 0 {
            return None;
        }
        match kind {
            NUMBER if size >= 4 => Some(u32::from_le_bytes([data[0], data[1], data[2], data[3]]).to_string()),
            TEXT | MORE_TEXT => {
                let units: Vec<u16> = data[..size as usize].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                let end = units.iter().position(|u| *u == 0).unwrap_or(units.len());
                Some(String::from_utf16_lossy(&units[..end]))
            }
            _ => None,
        }
    }

    pub fn settings() -> Proxies {
        unsafe {
            let mut key: Key = std::ptr::null_mut();
            let path = wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
            if RegOpenKeyExW(CURRENT_USER as Key, path.as_ptr(), 0, READ, &mut key) != 0 {
                return Proxies::default();
            }
            let enable = value(key, "ProxyEnable").is_some_and(|v| !v.is_empty() && v != "0");
            let server = value(key, "ProxyServer").unwrap_or_default();
            let skip = value(key, "ProxyOverride").unwrap_or_default();
            RegCloseKey(key);
            let by_scheme = windows_proxies(enable, &server);
            Proxies { by_scheme, past: if enable && !skip.is_empty() { Past::Windows(skip) } else { Past::None } }
        }
    }
}
