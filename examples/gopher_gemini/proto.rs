//! Gopher (RFC 1436) and Gemini (`text/gemini`) protocol parsers, built-in offline capsule, and
//! live zero-dependency TCP Gopher fetcher.

use rungui::{Color, RichDoc, TextStyle};
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DocKind {
    Gemtext,
    Gophermap,
    PlainText,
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
    pub links: Vec<LinkEntry>,
}

/// Resolve a relative Gemini/about link against a base URL.
pub fn resolve_url(base: &str, href: &str) -> String {
    let href = href.trim();
    if href.contains("://") || href.starts_with("about:") {
        return href.to_string();
    }
    if let Some((scheme, rest)) = base.split_once("://") {
        let host = rest.split('/').next().unwrap_or("");
        if href.starts_with('/') {
            return format!("{scheme}://{host}{href}");
        }
        let dir = match rest.rfind('/') {
            Some(i) => &rest[..=i],
            None => return format!("{scheme}://{host}/{href}"),
        };
        return format!("{scheme}://{dir}{href}");
    }
    href.to_string()
}

/// Parse Gemtext (`text/gemini`) into a [`RichDoc`] and extracted [`LinkEntry`] list.
pub fn render_gemtext(base_url: &str, src: &str) -> (RichDoc, Vec<LinkEntry>, String) {
    let mut doc = RichDoc::new();
    let mut links = vec![];
    let mut title = base_url.to_string();
    let mut in_pre = false;
    let mut pre_buf = String::new();

    for line in src.lines() {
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
        if let Some(h) = line.strip_prefix("### ") {
            doc.heading(3, h.trim());
        } else if let Some(h) = line.strip_prefix("## ") {
            doc.heading(2, h.trim());
        } else if let Some(h) = line.strip_prefix("# ") {
            let t = h.trim();
            if title == base_url {
                title = t.to_string();
            }
            doc.heading(1, t);
        } else if let Some(rest) = line.strip_prefix("=>") {
            let rest = rest.trim();
            let (raw_url, label) = match rest.split_once(char::is_whitespace) {
                Some((u, l)) => (u.trim(), l.trim()),
                None => (rest, rest),
            };
            if !raw_url.is_empty() {
                let target = resolve_url(base_url, raw_url);
                let display = if label.is_empty() { &target } else { label };
                doc.styled("  → ", TextStyle::new().bold().fg(Color::from_hex(0x0D9488)));
                doc.link(display, &target);
                doc.styled(
                    format!("  ({raw_url})\n"),
                    TextStyle::new().fg(Color::GRAY).scale(0.85),
                );
                links.push(LinkEntry {
                    kind_badge: "GEM".into(),
                    label: display.to_string(),
                    target,
                    is_query: false,
                });
            }
        } else if let Some(q) = line.strip_prefix('>') {
            doc.quote(q.trim());
        } else if let Some(item) = line.strip_prefix("* ") {
            doc.styled("  • ", TextStyle::new().bold().fg(Color::from_hex(0x2563EB)));
            doc.plain(format!("{item}\n"));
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
        let host = parts.get(2).copied().unwrap_or("");
        let port = parts.get(3).copied().unwrap_or("70");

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
            'g' | 'I' => ("IMG", Color::from_hex(0x7C3AED), false),
            'h' => ("WEB", Color::from_hex(0x2563EB), false),
            _ => ("BIN", Color::GRAY, false),
        };
        let target = if ty == 'h' && selector.starts_with("URL:") {
            selector.trim_start_matches("URL:").to_string()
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

/// Fetch either a built-in offline capsule page or a real live `gopher://` URL over TCP.
pub fn fetch_page(url: &str) -> PageData {
    let url = url.trim();
    if let Some(p) = builtin_page(url) {
        return p;
    }
    if let Some(rest) = url.strip_prefix("gopher://") {
        return fetch_gopher_tcp(url, rest);
    }
    if url.starts_with("gemini://") {
        let src = format!(
            "# Gemini Transport Notice\n\n\
            You requested:\n```\n{url}\n```\n\n\
            > Gemini requires TLS 1.2+. To keep rungui strictly zero-dependency, live network \
            fetching is enabled for plain-TCP `gopher://` servers while Gemini pages work via the \
            built-in `about:*` and `gemini://capsule.local/*` capsules.\n\n\
            => about:home Return to Start Capsule\n\
            => gopher://capsule.local/1/ Explore Built-in Gopher Hole\n"
        );
        return build_page(url, DocKind::Gemtext, src);
    }
    let src = format!(
        "# Unknown Address\n\nCould not open `{url}`.\n\n\
        Try one of:\n\
        => about:home Home Capsule\n\
        => about:gemtext Gemtext Spec & Examples\n\
        => gopher://capsule.local/1/ Local Gopher Hole\n"
    );
    build_page(url, DocKind::Gemtext, src)
}

fn fetch_gopher_tcp(full_url: &str, rest: &str) -> PageData {
    let (host_port, path) = match rest.split_once('/') {
        Some((hp, p)) => (hp, p),
        None => (rest, ""),
    };
    let addr = if host_port.contains(':') {
        host_port.to_string()
    } else {
        format!("{host_port}:70")
    };
    let (item_type, selector) = if let Some(first) = path.chars().next() {
        (first, &path[first.len_utf8()..])
    } else {
        ('1', "")
    };
    let res = (|| -> Result<String, String> {
        let sock = addr
            .to_socket_addrs()
            .map_err(|e| format!("DNS lookup failed for {addr}: {e}"))?
            .next()
            .ok_or_else(|| format!("No address resolved for {addr}"))?;
        let mut stream = TcpStream::connect_timeout(&sock, Duration::from_secs(3))
            .map_err(|e| format!("Connect failed to {addr}: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
        stream
            .write_all(format!("{selector}\r\n").as_bytes())
            .map_err(|e| format!("Write failed: {e}"))?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        while buf.len() < 256 * 1024 {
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
        Ok(String::from_utf8_lossy(&buf).into_owned())
    })();
    match res {
        Ok(body) => {
            let kind = if item_type == '1' || item_type == '7' {
                DocKind::Gophermap
            } else {
                DocKind::PlainText
            };
            build_page(full_url, kind, body)
        }
        Err(err) => {
            let src = format!(
                "# Gopher Fetch Error\n\n\
                Address: `{full_url}`\n\n\
                > {err}\n\n\
                => about:home Return Home\n\
                => gopher://capsule.local/1/ Browse Offline Gopher Hole\n"
            );
            build_page(full_url, DocKind::Gemtext, src)
        }
    }
}

pub fn build_page(url: &str, kind: DocKind, source: String) -> PageData {
    let (_, links, title) = match kind {
        DocKind::Gemtext => render_gemtext(url, &source),
        DocKind::Gophermap => render_gophermap(url, &source),
        DocKind::PlainText => (RichDoc::new(), vec![], url.to_string()),
    };
    PageData {
        url: url.to_string(),
        title,
        kind,
        source,
        links,
    }
}

pub fn render_page(page: &PageData) -> RichDoc {
    match page.kind {
        DocKind::Gemtext => render_gemtext(&page.url, &page.source).0,
        DocKind::Gophermap => render_gophermap(&page.url, &page.source).0,
        DocKind::PlainText => {
            let mut doc = RichDoc::new();
            doc.heading(3, &page.url);
            doc.code_block(&page.source);
            doc
        }
    }
}

fn builtin_page(url: &str) -> Option<PageData> {
    match url {
        "about:home" | "gemini://capsule.local/" => Some(build_page(
            url,
            DocKind::Gemtext,
            "# Smollnet — Gopher & Gemini Browser\n\n\
            Welcome to the rungui Gopher & Gemini browser example. Everything here renders using \
            native RichText spans, clickable links, a lazy virtual Tree sidebar, a virtual Links \
            table, and an interactive Canvas site-map.\n\n\
            ## Explore Local Capsule\n\
            => gemini://capsule.local/gemtext.gmi Gemtext Formatting Showcase\n\
            => gemini://capsule.local/architecture.gmi How rungui Virtual Views & RichText Work\n\
            => gemini://capsule.local/log.gmi Sample Capsule Devlog\n\
            => gopher://capsule.local/1/ Local Gopher Hole (RFC 1436 Menu)\n\n\
            ## Live Gopherspace (Plain TCP)\n\
            => gopher://gopher.floodgap.com/1/ Floodgap Systems (live TCP if online)\n\
            => gopher://sdf.org/1/ SDF Public Access UNIX System\n\n\
            > Tip: Click any link above, expand folders in the left navigation tree, or switch to \
            the Site Map tab to click previously visited nodes on the Canvas.\n"
                .into(),
        )),
        "gemini://capsule.local/gemtext.gmi" | "about:gemtext" => Some(build_page(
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
            => about:home Back to Home Capsule\n\
            => gemini://capsule.local/architecture.gmi Next: Architecture Notes\n"
                .into(),
        )),
        "gemini://capsule.local/architecture.gmi" => Some(build_page(
            url,
            DocKind::Gemtext,
            "# Architecture Notes\n\n\
            This browser exercises four major capabilities of rungui:\n\n\
            ## 1. RichText Document Rendering\n\
            Uses GtkTextView + GtkTextTag (GTK3), RichEdit + CHARFORMAT2W + EN_LINK (Win32), and \
            NSTextView + NSAttributedString (Cocoa/GNUstep).\n\n\
            ## 2. Virtualized Navigation Tree\n\
            The sidebar uses `Tree::set_data_source`: branches load lazily on expand and evict \
            descendants on collapse.\n\n\
            ## 3. Virtualized Links Table\n\
            The Links tab streams extracted links via `Table::set_data_source`.\n\n\
            ## 4. Interactive Canvas Site Map\n\
            Draws visited capsules as a node-link graph and handles clicks via `Canvas::on_mouse_down`.\n\n\
            => about:home Return Home\n\
            => gopher://capsule.local/1/ Visit Local Gopher Hole\n"
                .into(),
        )),
        "gemini://capsule.local/log.gmi" => Some(build_page(
            url,
            DocKind::Gemtext,
            "# Capsule Devlog\n\n\
            ## 2026-12-24 — Portable Canvas, RichText & Virtual Views\n\
            * Hardened layout, core, GTK, Win32, and Cocoa backends.\n\
            * Added O(1)-memory virtual tables (custom GtkTreeModel, LVS_OWNERDATA, NSTableViewDataSource).\n\
            * Added lazy virtual trees with automatic collapse eviction.\n\
            * Added portable 2D Canvas and RichText with hyperlink clicks.\n\n\
            => about:home Home\n\
            => gemini://capsule.local/gemtext.gmi Gemtext Showcase\n"
                .into(),
        )),
        "gopher://capsule.local/1/" => Some(build_page(
            url,
            DocKind::Gophermap,
            "i==================================================\tfake\tcapsule.local\t70\r\n\
            i   Welcome to the Local Gopher Hole (RFC 1436)   \tfake\tcapsule.local\t70\r\n\
            i==================================================\tfake\tcapsule.local\t70\r\n\
            0Read README.txt\t/readme.txt\tcapsule.local\t70\r\n\
            1Browse /docs Directory\t/docs\tcapsule.local\t70\r\n\
            7Search Local Capsule (Type-7 Query)\t/search\tcapsule.local\t70\r\n\
            hReturn to Gemini Start Capsule\tURL:about:home\tcapsule.local\t70\r\n\
            .\r\n"
                .into(),
        )),
        "gopher://capsule.local/1/docs" => Some(build_page(
            url,
            DocKind::Gophermap,
            "i/docs — Plain-Text Technical Notes\tfake\tcapsule.local\t70\r\n\
            0RFC 1436 Quick Reference\t/docs/rfc1436.txt\tcapsule.local\t70\r\n\
            1Up to Root Menu\t/\tcapsule.local\t70\r\n\
            .\r\n"
                .into(),
        )),
        "gopher://capsule.local/0/readme.txt" => Some(build_page(
            url,
            DocKind::PlainText,
            "RUNGUI GOPHER HOLE README\n\
            =========================\n\n\
            This is a Gopher type-0 plain text document served from the built-in\n\
            local capsule. Type-0 documents render in monospace for classic 70-column\n\
            Gopherspace phlogs and ASCII art.\n"
                .into(),
        )),
        "gopher://capsule.local/0/docs/rfc1436.txt" => Some(build_page(
            url,
            DocKind::PlainText,
            "RFC 1436 Gopher Item Types:\n\
              0 = Plain text file\n\
              1 = Gopher submenu (directory)\n\
              3 = Error message\n\
              7 = Full-text search query\n\
              g/I = GIF / Image file\n\
              h = HTML / URL link\n\
              i = Informational text line\n"
                .into(),
        )),
        u if u.starts_with("gopher://capsule.local/7/search?") => {
            let q = u.trim_start_matches("gopher://capsule.local/7/search?").to_lowercase();
            let mut map = format!("iSearch results for '{q}':\tfake\tcapsule.local\t70\r\n");
            let catalog = [
                ("0", "README.txt", "/readme.txt"),
                ("0", "RFC 1436 Quick Reference", "/docs/rfc1436.txt"),
                ("1", "Root Gopher Menu", "/"),
                ("h", "Gemtext Formatting Showcase", "URL:gemini://capsule.local/gemtext.gmi"),
                ("h", "Architecture Notes", "URL:gemini://capsule.local/architecture.gmi"),
            ];
            let mut hits = 0;
            for (ty, name, sel) in catalog {
                if q.is_empty() || name.to_lowercase().contains(&q) || sel.to_lowercase().contains(&q) {
                    map.push_str(&format!("{ty}{name}\t{sel}\tcapsule.local\t70\r\n"));
                    hits += 1;
                }
            }
            if hits == 0 {
                map.push_str("3No matching items found.\tfake\tcapsule.local\t70\r\n");
            }
            map.push_str(".\r\n");
            Some(build_page(u, DocKind::Gophermap, map))
        }
        _ => None,
    }
}
