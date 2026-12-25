//! Gopher (RFC 1436 / RFC 4266) and Gemini (`text/gemini`) protocol parsers, built-in offline
//! capsule with sample images & binaries, live zero-dependency TCP Gopher fetcher, and safe
//! OS external-viewer / web-browser launcher.

use crate::img;
use rungui::{Color, ImageData, RichDoc, TextStyle};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocKind {
    Gemtext,
    Gophermap,
    PlainText,
    Image,
    Binary,
    External,
}

#[derive(Clone, Debug)]
pub struct LinkEntry {
    pub kind_badge: String,
    pub label: String,
    pub target: String,
    #[cfg_attr(not(test), allow(dead_code))]
    pub is_query: bool,
}

#[derive(Clone, Debug)]
pub struct PageData {
    pub url: String,
    pub title: String,
    pub kind: DocKind,
    pub source: String,
    pub raw_bytes: Vec<u8>,
    pub image: Option<ImageData>,
    pub image_format: Option<String>,
    pub links: Vec<LinkEntry>,
    /// Present when a Gemini server returned status `10` (input) or `11` (sensitive input).
    pub input_prompt: Option<(String, bool)>,
}

/// True for external web/mail schemes that should be handed off to the system browser.
pub fn is_external_url(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("mailto:")
        || lower.starts_with("ftp://")
}

/// True if a URL points to an image (by Gopher type or file extension).
pub fn is_image_url(url: &str) -> bool {
    let u = url.trim();
    if let Some(rest) = u.strip_prefix("gopher://") {
        let (_, ty, _) = parse_gopher_url(rest);
        if matches!(ty, 'g' | 'I' | 'p') {
            return true;
        }
    }
    let clean = u.split('?').next().unwrap_or(u).to_ascii_lowercase();
    clean.ends_with(".png")
        || clean.ends_with(".gif")
        || clean.ends_with(".bmp")
        || clean.ends_with(".ppm")
        || clean.ends_with(".pgm")
        || clean.ends_with(".pnm")
        || clean.ends_with(".jpg")
        || clean.ends_with(".jpeg")
        || clean.ends_with(".webp")
}

/// True if a link can be expanded lazily in the sidebar link-graph tree without side effects.
pub fn is_expandable_link(url: &str) -> bool {
    let u = url.trim();
    if u.is_empty() || is_external_url(u) || is_image_url(u) {
        return false;
    }
    if let Some(rest) = u.strip_prefix("gopher://") {
        let (_, ty, sel) = parse_gopher_url(rest);
        if ty == '7' && !sel.contains('?') && !sel.contains('\t') {
            return false; // interactive search prompt requires user input first
        }
        return matches!(ty, '1' | '7');
    }
    if u.starts_with("about:") || u.starts_with("gemini://") {
        return !is_binary_extension(u);
    }
    false
}

/// Percent-encode a Gemini `10`/`11` query string per RFC 3986.
pub fn percent_encode_query(q: &str) -> String {
    let mut out = String::with_capacity(q.len());
    for &b in q.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn is_binary_extension(url: &str) -> bool {
    let clean = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    for ext in [
        ".bin", ".zip", ".tar", ".gz", ".pdf", ".mp3", ".ogg", ".wav", ".exe", ".dmg",
    ] {
        if clean.ends_with(ext) {
            return true;
        }
    }
    false
}

/// Parse `host[:port][/[type]selector]` per RFC 4266, gracefully handling URLs that omit the
/// single-character item type (defaulting to `'1'` menu).
pub fn parse_gopher_url(rest: &str) -> (String, char, String) {
    let (host_port, path) = match rest.split_once('/') {
        Some((hp, p)) => (hp, p),
        None => (rest, ""),
    };
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:70")
    };
    if path.is_empty() {
        return (addr, '1', String::new());
    }
    let mut chars = path.chars();
    let first = chars.next().unwrap_or('1');
    let tail = chars.as_str();
    let known_type = matches!(
        first,
        '0' | '1' | '2' | '3' | '4' | '5' | '6' | '7' | '8' | '9' | 'g' | 'h' | 'I' | 'p' | 's' | 'd'
    );
    // Treat `first` as an RFC 4266 item type if it is a known type char AND either nothing follows,
    // a `/` follows (standard `/1/docs`), or it is a digit type (`0..=9`) or `g`/`I`/`h` with selector.
    // Plain paths like `gopher://host/world` (where `w` is not a type) default to type `'1'`.
    if known_type {
        (addr, first, tail.to_string())
    } else {
        (addr, '1', format!("/{path}"))
    }
}

/// Heuristic: detect RFC 1436 Gophermap payloads even when the URL lacked a `/1` type prefix.
pub fn looks_like_gophermap(text: &str) -> bool {
    let mut valid_lines = 0usize;
    let mut checked = 0usize;
    for raw in text.lines() {
        let line = raw.trim_end_matches('\r');
        if line.is_empty() || line == "." {
            continue;
        }
        checked += 1;
        if checked > 40 {
            break;
        }
        let mut parts = line.split('\t');
        let p0 = parts.next();
        let p1 = parts.next();
        let p2 = parts.next();
        let p3 = parts.next();
        if let (Some(a), Some(_), Some(_), Some(port)) = (p0, p1, p2, p3) {
            if !a.is_empty() && port.trim().parse::<u16>().is_ok() {
                valid_lines += 1;
            }
        }
    }
    checked > 0 && valid_lines >= 2 && valid_lines * 2 >= checked
}

/// Resolve a relative Gemini/about link against a base URL.
pub fn resolve_url(base: &str, href: &str) -> String {
    let href = href.trim();
    if href.contains("://") || href.starts_with("about:") || href.starts_with("mailto:") {
        return href.to_string();
    }
    if let Some(rest) = base.strip_prefix("gemini://") {
        let host = rest.split('/').next().unwrap_or("capsule.local");
        if href.starts_with('/') {
            return format!("gemini://{host}{href}");
        }
        let prefix = match base.rfind('/') {
            Some(i) if i >= "gemini://".len() + host.len() => &base[..=i],
            _ => return format!("gemini://{host}/{href}"),
        };
        return format!("{prefix}{href}");
    }
    if href.starts_with('/') {
        return format!("gemini://capsule.local{href}");
    }
    format!("gemini://capsule.local/{href}")
}

/// Parse Gemtext (`text/gemini`) into a [`RichDoc`] and extracted [`LinkEntry`] list.
pub fn render_gemtext(base_url: &str, src: &str) -> (RichDoc, Vec<LinkEntry>, String) {
    let mut doc = RichDoc::new();
    let mut links = vec![];
    let mut title = base_url.to_string();
    let mut in_pre = false;
    let mut pre_buf = String::new();

    for raw in src.lines() {
        let line = raw.trim_end_matches('\r');
        if line.starts_with("```") {
            if in_pre {
                doc.code_block(&pre_buf);
                pre_buf.clear();
                in_pre = false;
            } else {
                in_pre = true;
            }
            continue;
        }
        if in_pre {
            pre_buf.push_str(line);
            pre_buf.push('\n');
            continue;
        }
        if let Some(h) = line.strip_prefix("###") {
            doc.heading(3, h.trim());
        } else if let Some(h) = line.strip_prefix("##") {
            doc.heading(2, h.trim());
        } else if let Some(h) = line.strip_prefix('#') {
            let t = h.trim();
            if title == base_url && !t.is_empty() {
                title = t.to_string();
            }
            doc.heading(1, t);
        } else if let Some(rest) = line.strip_prefix("=>") {
            let rest = rest.trim();
            if !rest.is_empty() {
                let (href, label) = match rest.find(char::is_whitespace) {
                    Some(i) => (&rest[..i], rest[i..].trim()),
                    None => (rest, rest),
                };
                let target = resolve_url(base_url, href);
                let disp = if label.is_empty() { &target } else { label };
                let (badge, col) = if is_image_url(&target) {
                    ("IMG", Color::from_hex(0x7C3AED))
                } else if is_external_url(&target) {
                    ("WEB", Color::from_hex(0x2563EB))
                } else if target.starts_with("gopher://") {
                    ("GPH", Color::from_hex(0x059669))
                } else {
                    ("GMI", Color::from_hex(0x0284C7))
                };
                doc.styled(
                    format!("  [{badge}] "),
                    TextStyle::new().bold().monospace().fg(col),
                );
                doc.link(disp, &target);
                if disp != target {
                    doc.styled(
                        format!("  ({target})"),
                        TextStyle::new().fg(Color::GRAY).scale(0.88),
                    );
                }
                doc.newline();
                links.push(LinkEntry {
                    kind_badge: badge.into(),
                    label: disp.to_string(),
                    target,
                    is_query: false,
                });
            }
        } else if let Some(q) = line.strip_prefix('>') {
            doc.quote(q.trim());
        } else if let Some(li) = line.strip_prefix("* ") {
            doc.styled("  • ", TextStyle::new().bold().fg(Color::from_hex(0x0284C7)));
            doc.plain(format!("{li}\n"));
        } else if line.trim().is_empty() {
            doc.newline();
        } else {
            doc.plain(format!("{line}\n"));
        }
    }
    if in_pre && !pre_buf.is_empty() {
        doc.code_block(&pre_buf);
    }
    (doc, links, title)
}

/// Parse an RFC 1436 Gophermap (`<type><display>\t<selector>\t<host>\t<port>`).
pub fn render_gophermap(base_url: &str, src: &str) -> (RichDoc, Vec<LinkEntry>, String) {
    let mut doc = RichDoc::new();
    let mut links = vec![];
    doc.heading(2, &format!("Gopher Menu — {base_url}"));

    for raw in src.lines() {
        let line = raw.trim_end_matches('\r');
        if line == "." || line.is_empty() {
            continue;
        }
        let mut chars = line.chars();
        let Some(ty) = chars.next() else { continue };
        let parts: Vec<&str> = chars.as_str().split('\t').collect();
        let display = parts.first().copied().unwrap_or("");
        let selector = parts.get(1).copied().unwrap_or("");
        let host = parts.get(2).copied().unwrap_or("").trim();
        let port = parts.get(3).copied().unwrap_or("70").trim();

        if ty == 'i' {
            doc.styled(format!("{display}\n"), TextStyle::new().monospace());
            continue;
        }
        if ty == '3' {
            doc.styled(
                format!("[ERR] {display}\n"),
                TextStyle::new().bold().fg(Color::RED).monospace(),
            );
            continue;
        }
        let (badge, badge_col, is_query) = match ty {
            '0' => ("TXT", Color::from_hex(0x0284C7), false),
            '1' => ("DIR", Color::from_hex(0x059669), false),
            '7' => ("QRY", Color::from_hex(0xD97706), true),
            'g' | 'I' | 'p' => ("IMG", Color::from_hex(0x7C3AED), false),
            'h' => ("WEB", Color::from_hex(0x2563EB), false),
            _ => ("BIN", Color::GRAY, false),
        };
        let url_sel = selector.trim_start_matches('/');
        let target = if ty == 'h' && url_sel.starts_with("URL:") {
            url_sel.trim_start_matches("URL:").to_string()
        } else if host == "capsule.local" {
            format!("gopher://capsule.local/{ty}{selector}")
        } else if port == "70" || port.is_empty() {
            format!("gopher://{host}/{ty}{selector}")
        } else {
            format!("gopher://{host}:{port}/{ty}{selector}")
        };
        doc.styled(
            format!("[{badge}] "),
            TextStyle::new()
                .bold()
                .monospace()
                .fg(Color::WHITE)
                .bg(badge_col),
        );
        doc.link(display, &target);
        doc.newline();
        links.push(LinkEntry {
            kind_badge: badge.into(),
            label: display.to_string(),
            target,
            is_query,
        });
    }
    (doc, links, format!("Gopher: {base_url}"))
}

/// Fetch a built-in capsule page, live TCP `gopher://` resource, or classify an external URL.
pub fn fetch_page(url: &str) -> PageData {
    let url = url.trim();
    if let Some(p) = builtin_page(url) {
        return p;
    }
    if is_external_url(url) {
        let src = format!(
            "# External Link\n\n\
            This address uses an external scheme outside Gopher/Gemini:\n\n\
            ```\n{url}\n```\n\n\
            Use **Open in Browser** above to launch your system web browser or handler.\n"
        );
        return PageData {
            url: url.to_string(),
            title: format!("External: {url}"),
            kind: DocKind::External,
            source: src,
            raw_bytes: url.as_bytes().to_vec(),
            image: None,
            image_format: None,
            links: vec![],
            input_prompt: None,
        };
    }
    if let Some(rest) = url.strip_prefix("gopher://") {
        return fetch_gopher_tcp(url, rest);
    }
    if url.starts_with("gemini://") {
        return fetch_gemini_tls(url);
    }
    let src = format!(
        "# Unknown Address\n\nCould not open `{url}`.\n\n\
        Try one of:\n\
        => about:home Home Capsule\n\
        => about:gemtext Gemtext Spec & Examples\n\
        => gopher://capsule.local/1/ Local Gopher Hole\n"
    );
    build_text_page(url, DocKind::Gemtext, src)
}

fn fetch_gopher_tcp(full_url: &str, rest: &str) -> PageData {
    let (addr, item_type, raw_selector) = parse_gopher_url(rest);
    // Per RFC 1436, Type-7 search queries travel as `selector<TAB>query\r\n`.
    let wire_selector = if item_type == '7' {
        match raw_selector.split_once('?') {
            Some((sel, q)) => format!("{sel}\t{q}"),
            None => raw_selector.clone(),
        }
    } else {
        raw_selector.clone()
    };

    let res = (|| -> Result<Vec<u8>, String> {
        let sock = addr
            .to_socket_addrs()
            .map_err(|e| format!("DNS lookup failed for {addr}: {e}"))?
            .next()
            .ok_or_else(|| format!("No address resolved for {addr}"))?;
        let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(4))
            .map_err(|e| format!("Connect failed to {addr}: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(4)));
        stream
            .write_all(format!("{wire_selector}\r\n").as_bytes())
            .map_err(|e| format!("Write failed: {e}"))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        // Up to 4 MiB so images / files download cleanly while remaining bounded.
        while buf.len() < 4 * 1024 * 1024 {
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                Err(e) => {
                    if buf.is_empty() {
                        return Err(format!("Read failed: {e}"));
                    }
                    break;
                }
            }
        }
        Ok(buf)
    })();

    match res {
        Ok(bytes) => build_gopher_response(full_url, item_type, bytes),
        Err(err) => {
            let src = format!(
                "# Gopher Fetch Error\n\n\
                Address: `{full_url}`\n\n\
                > {err}\n\n\
                => about:home Return Home\n\
                => gopher://capsule.local/1/ Browse Offline Gopher Hole\n"
            );
            build_text_page(full_url, DocKind::Gemtext, src)
        }
    }
}

fn build_gopher_response(full_url: &str, item_type: char, bytes: Vec<u8>) -> PageData {
    // 1. Sniff decodable inline images regardless of type byte.
    if matches!(item_type, 'g' | 'I' | 'p') || is_image_url(full_url) {
        return build_binary_or_image_page(full_url, bytes);
    }
    if matches!(item_type, '4' | '5' | '6' | '9' | 's' | 'd') {
        return build_binary_or_image_page(full_url, bytes);
    }
    let body = String::from_utf8_lossy(&bytes).into_owned();
    // 2. Always treat type '1'/'7' as Gophermap, AND auto-detect Gophermaps when a server
    //    returns RFC 1436 menu lines under an ambiguous or omitted type.
    if item_type == '1' || item_type == '7' || (item_type != '0' && looks_like_gophermap(&body)) {
        return PageData {
            raw_bytes: bytes,
            ..build_text_page(full_url, DocKind::Gophermap, body)
        };
    }
    if item_type == '0' && looks_like_gophermap(&body) && body.lines().take(5).all(|l| l.contains('\t')) {
        return PageData {
            raw_bytes: bytes,
            ..build_text_page(full_url, DocKind::Gophermap, body)
        };
    }
    if item_type == 'h' {
        return build_binary_or_image_page(full_url, bytes);
    }
    PageData {
        raw_bytes: bytes,
        ..build_text_page(full_url, DocKind::PlainText, body)
    }
}

pub fn build_text_page(url: &str, kind: DocKind, source: String) -> PageData {
    let (_, links, title) = match kind {
        DocKind::Gemtext => render_gemtext(url, &source),
        DocKind::Gophermap => render_gophermap(url, &source),
        _ => (RichDoc::new(), vec![], url.to_string()),
    };
    let raw_bytes = source.as_bytes().to_vec();
    PageData {
        url: url.to_string(),
        title,
        kind,
        source,
        raw_bytes,
        image: None,
        image_format: None,
        links,
        input_prompt: None,
    }
}

pub fn build_binary_or_image_page(url: &str, bytes: Vec<u8>) -> PageData {
    if let Some((decoded, fmt)) = img::decode_image(&bytes) {
        let info = format!(
            "Inline {fmt} image — {}x{} px ({} bytes)\nURL: {url}\n",
            decoded.w,
            decoded.h,
            bytes.len()
        );
        return PageData {
            url: url.to_string(),
            title: format!("Image ({fmt} {}x{}): {url}", decoded.w, decoded.h),
            kind: DocKind::Image,
            source: info,
            raw_bytes: bytes,
            image: Some(decoded),
            image_format: Some(fmt.to_string()),
            links: vec![],
            input_prompt: None,
        };
    }
    let ext = img::guess_extension(url, &bytes);
    let hex = hex_preview(&bytes, 256);
    let src = format!(
        "# Binary / Unsupported Media (.{ext})\n\n\
        Address: `{url}`\n\
        Size: {} bytes\n\n\
        Use **Save As...** or **Open Externally** in the bar above to save or launch this file \
        in your system's default viewer.\n\n\
        ## Hex Preview (first {} bytes)\n\
        ```\n{hex}```\n",
        bytes.len(),
        bytes.len().min(256)
    );
    PageData {
        url: url.to_string(),
        title: format!("File (.{ext}, {} bytes)", bytes.len()),
        kind: DocKind::Binary,
        source: src,
        raw_bytes: bytes,
        image: None,
        image_format: None,
        links: vec![],
        input_prompt: None,
    }
}

// ------------------------------------------------------------------ Live Gemini over TLS (port 1965)

/// Parse `gemini://host[:port]/...` into `(host, port)`.
pub fn parse_gemini_authority(url: &str) -> Option<(String, u16)> {
    let rest = url.strip_prefix("gemini://")?;
    let auth = rest.split(['/', '?']).next()?;
    if auth.is_empty() {
        return None;
    }
    if let Some(bracket) = auth.strip_prefix('[') {
        let (host, tail) = bracket.split_once(']')?;
        let port = tail
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or(1965);
        return Some((host.to_string(), port));
    }
    match auth.rsplit_once(':') {
        Some((h, p)) => Some((h.to_string(), p.parse::<u16>().unwrap_or(1965))),
        None => Some((auth.to_string(), 1965)),
    }
}

/// Parse a raw Gemini wire response (`<STATUS><SPACE><META>\r\n<BODY>`).
pub fn parse_gemini_response(url: &str, raw: &[u8]) -> Result<(u16, String, Vec<u8>), String> {
    let mut header_end = None;
    for i in 0..raw.len().saturating_sub(1).min(2048) {
        if raw[i] == b'\r' && raw[i + 1] == b'\n' {
            header_end = Some((i, i + 2));
            break;
        }
        if raw[i] == b'\n' {
            header_end = Some((i, i + 1));
            break;
        }
    }
    let (h_end, body_start) = header_end
        .ok_or_else(|| format!("Malformed Gemini response from {url} (no CRLF header)"))?;
    let header = String::from_utf8_lossy(&raw[..h_end]);
    let mut parts = header.splitn(2, [' ', '\t']);
    let code_str = parts.next().unwrap_or("").trim();
    let code: u16 = code_str
        .parse()
        .map_err(|_| format!("Invalid Gemini status `{code_str}` from {url}"))?;
    let meta = parts.next().unwrap_or("").trim().to_string();
    Ok((code, meta, raw[body_start..].to_vec()))
}

fn fetch_gemini_tls(initial_url: &str) -> PageData {
    let mut current = initial_url.to_string();
    for _hop in 0..5 {
        let Some((host, port)) = parse_gemini_authority(&current) else {
            return build_text_page(
                &current,
                DocKind::Gemtext,
                format!("# Invalid Gemini URL\n\n`{current}`\n\n=> about:home Home\n"),
            );
        };
        let wire = match tls_exchange(&host, port, &format!("{current}\r\n")) {
            Ok(b) => b,
            Err(err) => {
                let src = format!(
                    "# Gemini Fetch Error\n\n\
                    Address: `{current}`\n\n\
                    > {err}\n\n\
                    => about:home Return Home\n\
                    => gemini://capsule.local/gemtext.gmi Local Gemtext Showcase\n"
                );
                return build_text_page(&current, DocKind::Gemtext, src);
            }
        };
        let (status, meta, body) = match parse_gemini_response(&current, &wire) {
            Ok(r) => r,
            Err(err) => {
                return build_text_page(
                    &current,
                    DocKind::Gemtext,
                    format!("# Gemini Protocol Error\n\n> {err}\n\n=> about:home Home\n"),
                );
            }
        };
        match status / 10 {
            1 => {
                let sensitive = status == 11;
                let prompt_text = if meta.is_empty() {
                    "Server requests input:".to_string()
                } else {
                    meta
                };
                let mut page = build_text_page(
                    &current,
                    DocKind::Gemtext,
                    format!(
                        "# Input Required (Status {status})\n\n> {prompt_text}\n\n\
                        Submit a query via the prompt or address bar (`{current}?query`).\n"
                    ),
                );
                page.input_prompt = Some((prompt_text, sensitive));
                return page;
            }
            2 => {
                let mime = meta
                    .split(';')
                    .next()
                    .unwrap_or("text/gemini")
                    .trim()
                    .to_ascii_lowercase();
                if mime.is_empty() || mime == "text/gemini" {
                    let text = String::from_utf8_lossy(&body).into_owned();
                    return PageData {
                        raw_bytes: body,
                        ..build_text_page(&current, DocKind::Gemtext, text)
                    };
                }
                if mime.starts_with("image/") {
                    return build_binary_or_image_page(&current, body);
                }
                if mime.starts_with("text/") {
                    let text = String::from_utf8_lossy(&body).into_owned();
                    return PageData {
                        raw_bytes: body,
                        ..build_text_page(&current, DocKind::PlainText, text)
                    };
                }
                return build_binary_or_image_page(&current, body);
            }
            3 => {
                if meta.is_empty() {
                    return build_text_page(
                        &current,
                        DocKind::Gemtext,
                        "# Empty Redirect\n\n=> about:home Home\n".into(),
                    );
                }
                let next = resolve_url(&current, &meta);
                if !next.starts_with("gemini://") {
                    return fetch_page(&next);
                }
                current = next;
                continue;
            }
            _ => {
                let src = format!(
                    "# Gemini Status {status}\n\n\
                    Address: `{current}`\n\n\
                    > {meta}\n\n\
                    => about:home Return Home\n"
                );
                return build_text_page(&current, DocKind::Gemtext, src);
            }
        }
    }
    build_text_page(
        &current,
        DocKind::Gemtext,
        format!("# Too Many Redirects\n\nStopped at `{current}`.\n\n=> about:home Home\n"),
    )
}

/// Perform a single Gemini TLS request/response exchange.
/// On Unix, dynamically loads system `libssl` (`libssl.so.3` / `libssl.so.1.1` / `libssl.dylib`)
/// with zero Rust crate dependencies; falls back to `openssl s_client` if `libssl` is absent.
fn tls_exchange(host: &str, port: u16, request: &str) -> Result<Vec<u8>, String> {
    #[cfg(unix)]
    if let Some(res) = tls_libssl::exchange(host, port, request) {
        return res;
    }
    tls_openssl_cli(host, port, request)
}

fn tls_openssl_cli(host: &str, port: u16, request: &str) -> Result<Vec<u8>, String> {
    use std::process::Stdio;
    let mut child = Command::new("openssl")
        .args([
            "s_client",
            "-quiet",
            "-no_ign_eof",
            "-connect",
            &format!("{host}:{port}"),
            "-servername",
            host,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("TLS unavailable (no libssl or openssl CLI): {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(request.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("openssl s_client failed: {e}"))?;
    if out.stdout.is_empty() {
        return Err(format!("Could not connect via TLS to {host}:{port}"));
    }
    Ok(out.stdout)
}

#[cfg(unix)]
mod tls_libssl {
    use std::ffi::{CString, c_char, c_int, c_long, c_void};
    use std::net::{TcpStream, ToSocketAddrs};
    use std::os::fd::AsRawFd;
    use std::sync::OnceLock;
    use std::time::Duration;

    const RTLD_LAZY: c_int = 1;
    const SSL_CTRL_SET_TLSEXT_HOSTNAME: c_int = 55;
    const TLSEXT_NAMETYPE_HOST_NAME: c_long = 0;

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    type FnTlsMethod = unsafe extern "C" fn() -> *const c_void;
    type FnCtxNew = unsafe extern "C" fn(*const c_void) -> *mut c_void;
    type FnCtxFree = unsafe extern "C" fn(*mut c_void);
    type FnSslNew = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
    type FnSslFree = unsafe extern "C" fn(*mut c_void);
    type FnSslSetFd = unsafe extern "C" fn(*mut c_void, c_int) -> c_int;
    type FnSslCtrl = unsafe extern "C" fn(*mut c_void, c_int, c_long, *mut c_void) -> c_long;
    type FnSslConnect = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnSslWrite = unsafe extern "C" fn(*mut c_void, *const c_void, c_int) -> c_int;
    type FnSslRead = unsafe extern "C" fn(*mut c_void, *mut c_void, c_int) -> c_int;
    type FnSslShutdown = unsafe extern "C" fn(*mut c_void) -> c_int;

    struct SslApi {
        tls_client_method: FnTlsMethod,
        ctx_new: FnCtxNew,
        ctx_free: FnCtxFree,
        ssl_new: FnSslNew,
        ssl_free: FnSslFree,
        ssl_set_fd: FnSslSetFd,
        ssl_ctrl: FnSslCtrl,
        ssl_connect: FnSslConnect,
        ssl_write: FnSslWrite,
        ssl_read: FnSslRead,
        ssl_shutdown: FnSslShutdown,
    }

    unsafe impl Send for SslApi {}
    unsafe impl Sync for SslApi {}

    fn api() -> Option<&'static SslApi> {
        static API: OnceLock<Option<SslApi>> = OnceLock::new();
        API.get_or_init(|| unsafe {
            #[cfg(target_os = "macos")]
            let libs = ["libssl.3.dylib", "libssl.dylib", "/opt/homebrew/lib/libssl.dylib"];
            #[cfg(not(target_os = "macos"))]
            let libs = ["libssl.so.3", "libssl.so.1.1", "libssl.so"];
            let mut handle: *mut c_void = std::ptr::null_mut();
            for name in libs {
                if let Ok(c) = CString::new(name) {
                    let h = dlopen(c.as_ptr(), RTLD_LAZY);
                    if !h.is_null() {
                        handle = h;
                        break;
                    }
                }
            }
            if handle.is_null() {
                return None;
            }
            macro_rules! sym {
                ($name:literal, $ty:ty) => {{
                    let c = CString::new($name).ok()?;
                    let p = dlsym(handle, c.as_ptr());
                    if p.is_null() {
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            Some(SslApi {
                tls_client_method: sym!("TLS_client_method", FnTlsMethod),
                ctx_new: sym!("SSL_CTX_new", FnCtxNew),
                ctx_free: sym!("SSL_CTX_free", FnCtxFree),
                ssl_new: sym!("SSL_new", FnSslNew),
                ssl_free: sym!("SSL_free", FnSslFree),
                ssl_set_fd: sym!("SSL_set_fd", FnSslSetFd),
                ssl_ctrl: sym!("SSL_ctrl", FnSslCtrl),
                ssl_connect: sym!("SSL_connect", FnSslConnect),
                ssl_write: sym!("SSL_write", FnSslWrite),
                ssl_read: sym!("SSL_read", FnSslRead),
                ssl_shutdown: sym!("SSL_shutdown", FnSslShutdown),
            })
        })
        .as_ref()
    }

    pub fn exchange(host: &str, port: u16, request: &str) -> Option<Result<Vec<u8>, String>> {
        let a = api()?;
        Some((|| -> Result<Vec<u8>, String> {
            let addr = format!("{host}:{port}");
            let sock = addr
                .to_socket_addrs()
                .map_err(|e| format!("DNS lookup failed for {addr}: {e}"))?
                .next()
                .ok_or_else(|| format!("No address resolved for {addr}"))?;
            let stream = TcpStream::connect_timeout(&sock, Duration::from_secs(4))
                .map_err(|e| format!("TCP connect failed to {addr}: {e}"))?;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(4)));

            let c_host = CString::new(host).map_err(|_| "Invalid host name".to_string())?;
            unsafe {
                let ctx = (a.ctx_new)((a.tls_client_method)());
                if ctx.is_null() {
                    return Err("SSL_CTX_new failed".into());
                }
                let ssl = (a.ssl_new)(ctx);
                if ssl.is_null() {
                    (a.ctx_free)(ctx);
                    return Err("SSL_new failed".into());
                }
                let _ = (a.ssl_ctrl)(
                    ssl,
                    SSL_CTRL_SET_TLSEXT_HOSTNAME,
                    TLSEXT_NAMETYPE_HOST_NAME,
                    c_host.as_ptr() as *mut c_void,
                );
                (a.ssl_set_fd)(ssl, stream.as_raw_fd());
                let res = (|| -> Result<Vec<u8>, String> {
                    if (a.ssl_connect)(ssl) != 1 {
                        return Err(format!("TLS handshake failed with {addr}"));
                    }
                    let req = request.as_bytes();
                    let wrote = (a.ssl_write)(ssl, req.as_ptr().cast(), req.len() as c_int);
                    if wrote <= 0 {
                        return Err(format!("TLS write failed to {addr}"));
                    }
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 8192];
                    while buf.len() < 4 * 1024 * 1024 {
                        let n = (a.ssl_read)(ssl, chunk.as_mut_ptr().cast(), chunk.len() as c_int);
                        if n <= 0 {
                            break;
                        }
                        buf.extend_from_slice(&chunk[..n as usize]);
                    }
                    let _ = (a.ssl_shutdown)(ssl);
                    if buf.is_empty() {
                        return Err(format!("Empty Gemini response from {addr}"));
                    }
                    Ok(buf)
                })();
                (a.ssl_free)(ssl);
                (a.ctx_free)(ctx);
                res
            }
        })())
    }
}

fn hex_preview(bytes: &[u8], max_bytes: usize) -> String {
    let mut out = String::new();
    for (i, chunk) in bytes.iter().take(max_bytes).collect::<Vec<_>>().chunks(16).enumerate() {
        out.push_str(&format!("{:04x}  ", i * 16));
        for j in 0..16 {
            if let Some(&b) = chunk.get(j) {
                out.push_str(&format!("{b:02x} "));
            } else {
                out.push_str("   ");
            }
        }
        out.push(' ');
        for &&b in chunk {
            let c = if b.is_ascii_graphic() || b == b' ' {
                b as char
            } else {
                '.'
            };
            out.push(c);
        }
        out.push('\n');
    }
    out
}

pub fn render_page(page: &PageData) -> RichDoc {
    match page.kind {
        DocKind::Gemtext | DocKind::Binary | DocKind::External => {
            render_gemtext(&page.url, &page.source).0
        }
        DocKind::Gophermap => render_gophermap(&page.url, &page.source).0,
        DocKind::Image => {
            let mut doc = RichDoc::new();
            let fmt = page.image_format.as_deref().unwrap_or("Image");
            doc.heading(2, &format!("Inline {fmt} Image"));
            doc.plain(&page.source);
            doc.newline();
            doc.styled(
                "Displayed inline above. Use Save As... or Open Externally to export or inspect at full resolution.\n",
                TextStyle::new().italic().fg(Color::GRAY),
            );
            doc
        }
        DocKind::PlainText => {
            let mut doc = RichDoc::new();
            doc.heading(3, &page.url);
            doc.code_block(&page.source);
            doc
        }
    }
}

/// Launch a URL or local file path using the OS default browser / application (no shell quoting).
pub fn spawn_external(target: &str) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(target);
        c
    };
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = Command::new("cmd");
        c.args(["/C", "start", "", target]);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(target);
        c
    };
    cmd.spawn()
        .map(|_| ())
        .map_err(|e| format!("Failed to launch external handler for {target}: {e}"))
}

/// Write `bytes` to a temporary file with an appropriate extension and open it in the OS viewer.
pub fn open_bytes_externally(url: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    let ext = img::guess_extension(url, bytes);
    let mut h: u64 = 0xcbf29ce484222325;
    for &b in url.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    let path = std::env::temp_dir().join(format!("rungui-smollnet-{h:016x}.{ext}"));
    std::fs::write(&path, bytes)
        .map_err(|e| format!("Could not write temp file {}: {e}", path.display()))?;
    spawn_external(&path.to_string_lossy())?;
    Ok(path)
}

fn builtin_page(url: &str) -> Option<PageData> {
    match url {
        "about:home" | "gemini://capsule.local/" => Some(build_text_page(
            url,
            DocKind::Gemtext,
            "# Smollnet — Gopher & Gemini Browser\n\n\
            Welcome to the rungui Gopher & Gemini browser example. Each top-level entry in the \
            sidebar is an independent retained session whose outgoing links can be expanded \
            recursively before navigating.\n\n\
            ## Explore Local Capsule\n\
            => gemini://capsule.local/banner.bmp Capsule Orbital Diagram (Inline BMP)\n\
            => gemini://capsule.local/gemtext.gmi Gemtext Formatting Showcase\n\
            => gemini://capsule.local/architecture.gmi How rungui Virtual Views & RichText Work\n\
            => gemini://capsule.local/log.gmi Sample Capsule Devlog\n\
            => gopher://capsule.local/1/ Local Gopher Hole (RFC 1436 Menu)\n\n\
            ## Live Geminispace & Gopherspace\n\
            => gemini://geminiprotocol.net/ Project Gemini Official Capsule (Live TLS)\n\
            => gemini://geminispace.info/ Geminispace Search Engine (Live TLS)\n\
            => gemini://warmedal.se/~antenna/ Antenna Capsule Feed Aggregator (Live TLS)\n\
            => gopher://gopher.floodgap.com/1/ Floodgap Systems (Live Gopher TCP)\n\
            => gopher://sdf.org/1/ SDF Public Access UNIX System (Live Gopher TCP)\n\
            => https://geminiprotocol.net/ Project Gemini Website (External Browser)\n\n\
            > Tip: Expand any session in the sidebar to inspect its outgoing links (and their \
            links) lazily. Click Re-anchor to root the active session at its current page.\n"
                .into(),
        )),
        "gemini://capsule.local/banner.bmp" => {
            Some(build_binary_or_image_page(url, img::sample_capsule_bmp()))
        }
        "gopher://capsule.local/g/logo.gif" => {
            Some(build_binary_or_image_page(url, img::sample_gopher_gif()))
        }
        "gopher://capsule.local/9/sample.bin" => {
            let mut payload = b"RUNGUI-SAMPLE-ARCHIVE\x00\x01\x02\x03".to_vec();
            for i in 0u8..128 {
                payload.push(i.wrapping_mul(17).wrapping_add(5));
            }
            Some(build_binary_or_image_page(url, payload))
        }
        "gemini://capsule.local/gemtext.gmi" | "about:gemtext" => Some(build_text_page(
            url,
            DocKind::Gemtext,
            "# Gemtext Formatting Showcase\n\n\
            Gemtext (`text/gemini`) is a minimalist line-oriented markup language designed for \
            clean, distraction-free reading.\n\n\
            ## Level 2 Heading\n\
            ### Level 3 Subheading\n\n\
            * Bullet item one: lightweight native rendering\n\
            * Bullet item two: clickable links via RichText::on_link\n\
            * Bullet item three: zero external dependencies\n\n\
            > \"Perfection is achieved, not when there is nothing more to add, but when there is \
            nothing left to take away.\" — Antoine de Saint-Exupéry\n\n\
            ```rust\n\
            let mut doc = RichDoc::new();\n\
            doc.heading(1, \"Hello Gemtext\")\n\
               .paragraph(\"Styled spans with links.\")\n\
               .link(\"Visit Home\", \"about:home\");\n\
            rich_text.set_doc(&doc);\n\
            ```\n\n\
            => gemini://capsule.local/banner.bmp View Inline Capsule Banner (BMP)\n\
            => about:home Back to Home Capsule\n\
            => gemini://capsule.local/architecture.gmi Next: Architecture Notes\n"
                .into(),
        )),
        "gemini://capsule.local/architecture.gmi" => Some(build_text_page(
            url,
            DocKind::Gemtext,
            "# Architecture Notes\n\n\
            This browser exercises four major capabilities of rungui:\n\n\
            ## 1. RichText Document & Inline Image Viewing\n\
            Uses native RichText spans plus zero-dependency PNG/GIF/BMP/PPM decoders displayed \
            inline with Save As and Open Externally actions.\n\n\
            ## 2. Multi-Session Recursive Link-Graph Sidebar\n\
            The sidebar uses `Tree::set_data_source`: each session holds its own history and \
            lets you lazily expand outgoing links to arbitrary depth.\n\n\
            ## 3. Virtualized Links Table\n\
            The Links tab streams extracted links via `Table::set_data_source`.\n\n\
            ## 4. Interactive Canvas Site Map\n\
            Draws visited capsules as a node-link graph and handles clicks via `Canvas::on_mouse_down`.\n\n\
            => about:home Return Home\n\
            => gopher://capsule.local/1/ Visit Local Gopher Hole\n\
            => gemini://capsule.local/log.gmi Read Capsule Devlog\n"
                .into(),
        )),
        "gemini://capsule.local/log.gmi" => Some(build_text_page(
            url,
            DocKind::Gemtext,
            "# Capsule Devlog\n\n\
            ## 2026-12-25 — Multi-Session Link Tree & Inline Images\n\
            * Added retained multi-session sidebar with lazy recursive outgoing-link expansion.\n\
            * Added Re-anchor Session action to re-root a session at the current page.\n\
            * Added zero-dependency PNG, GIF, BMP, and PNM inline image viewers.\n\
            * Added Save As, Open Externally, and system Web Browser hand-off.\n\n\
            => about:home Home\n\
            => gemini://capsule.local/gemtext.gmi Gemtext Showcase\n\
            => gopher://capsule.local/g/logo.gif View Gopher GIF Badge\n"
                .into(),
        )),
        "gopher://capsule.local/1/" => Some(build_text_page(
            url,
            DocKind::Gophermap,
            "i==================================================\tfake\tcapsule.local\t70\r\n\
            i   Welcome to the Local Gopher Hole (RFC 1436)   \tfake\tcapsule.local\t70\r\n\
            i==================================================\tfake\tcapsule.local\t70\r\n\
            0Read README.txt\t/readme.txt\tcapsule.local\t70\r\n\
            1Browse /docs Directory\t/docs\tcapsule.local\t70\r\n\
            gView Gopher Globe Badge (Inline GIF)\t/logo.gif\tcapsule.local\t70\r\n\
            9Download Sample Binary File\t/sample.bin\tcapsule.local\t70\r\n\
            7Search Local Capsule (Type-7 Query)\t/search\tcapsule.local\t70\r\n\
            hGopher Protocol on Wikipedia (Web)\tURL:https://en.wikipedia.org/wiki/Gopher_(protocol)\tcapsule.local\t70\r\n\
            hReturn to Gemini Start Capsule\tURL:about:home\tcapsule.local\t70\r\n\
            .\r\n"
                .into(),
        )),
        "gopher://capsule.local/1/docs" => Some(build_text_page(
            url,
            DocKind::Gophermap,
            "i/docs — Plain-Text Technical Notes\tfake\tcapsule.local\t70\r\n\
            0RFC 1436 Quick Reference\t/docs/rfc1436.txt\tcapsule.local\t70\r\n\
            gGopher Badge (Inline GIF)\t/logo.gif\tcapsule.local\t70\r\n\
            1Up to Root Menu\t/\tcapsule.local\t70\r\n\
            .\r\n"
                .into(),
        )),
        "gopher://capsule.local/0/readme.txt" => Some(build_text_page(
            url,
            DocKind::PlainText,
            "RUNGUI GOPHER HOLE README\n\
            =========================\n\n\
            This is a Gopher type-0 plain text document served from the built-in\n\
            local capsule. Type-0 documents render in monospace for classic 70-column\n\
            Gopherspace phlogs and ASCII art.\n"
                .into(),
        )),
        "gopher://capsule.local/0/docs/rfc1436.txt" => Some(build_text_page(
            url,
            DocKind::PlainText,
            "RFC 1436 Gopher Item Types:\n\
              0 = Plain text file\n\
              1 = Gopher submenu (directory)\n\
              3 = Error message\n\
              7 = Full-text search query\n\
              9 = Binary file\n\
              g/I = GIF / Image file\n\
              h = HTML / URL link\n\
              i = Informational text line\n"
                .into(),
        )),
        u if u.starts_with("gopher://capsule.local/7/search?") => {
            let q = u
                .trim_start_matches("gopher://capsule.local/7/search?")
                .to_lowercase();
            let mut map = format!("iSearch results for '{q}':\tfake\tcapsule.local\t70\r\n");
            let catalog = [
                ("0", "README.txt", "/readme.txt"),
                ("0", "RFC 1436 Quick Reference", "/docs/rfc1436.txt"),
                ("g", "Gopher Badge (GIF)", "/logo.gif"),
                ("1", "Root Gopher Menu", "/"),
                (
                    "h",
                    "Gemtext Formatting Showcase",
                    "URL:gemini://capsule.local/gemtext.gmi",
                ),
                (
                    "h",
                    "Architecture Notes",
                    "URL:gemini://capsule.local/architecture.gmi",
                ),
            ];
            let mut hits = 0;
            for (ty, name, sel) in catalog {
                if q.is_empty()
                    || name.to_lowercase().contains(&q)
                    || sel.to_lowercase().contains(&q)
                {
                    map.push_str(&format!("{ty}{name}\t{sel}\tcapsule.local\t70\r\n"));
                    hits += 1;
                }
            }
            if hits == 0 {
                map.push_str("3No matching items found.\tfake\tcapsule.local\t70\r\n");
            }
            map.push_str(".\r\n");
            Some(build_text_page(u, DocKind::Gophermap, map))
        }
        _ => None,
    }
}
