//! Zero-dependency image decoders (PNG, GIF, BMP, PPM/PGM) and built-in sample images
//! for the Gopher & Gemini browser example.

use rungui::ImageData;

const MAX_EDGE: u32 = 4096;

/// Sniff magic bytes and decode PNG, GIF, BMP, or PPM/PGM into RGBA [`ImageData`].
/// Returns `(image, format_label)`.
pub fn decode_image(bytes: &[u8]) -> Option<(ImageData, &'static str)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        parse_png(bytes).map(|img| (img, "PNG"))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        parse_gif(bytes).map(|img| (img, "GIF"))
    } else if bytes.starts_with(b"BM") {
        parse_bmp(bytes).map(|img| (img, "BMP"))
    } else if bytes.starts_with(b"P6")
        || bytes.starts_with(b"P3")
        || bytes.starts_with(b"P5")
        || bytes.starts_with(b"P2")
    {
        parse_pnm(bytes).map(|img| (img, "PNM"))
    } else {
        None
    }
}

/// Guess a file extension for saving / opening externally from magic bytes or URL.
pub fn guess_extension(url: &str, bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return "png";
    }
    if bytes.starts_with(b"GIF8") {
        return "gif";
    }
    if bytes.starts_with(b"\xFF\xD8\xFF") {
        return "jpg";
    }
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        return "webp";
    }
    if bytes.starts_with(b"BM") {
        return "bmp";
    }
    if bytes.starts_with(b"%PDF-") {
        return "pdf";
    }
    if bytes.starts_with(b"PK\x03\x04") {
        return "zip";
    }
    if bytes.starts_with(b"P6") || bytes.starts_with(b"P3") {
        return "ppm";
    }
    let clean = url.split('?').next().unwrap_or(url);
    if let Some((_, ext)) = clean.rsplit_once('.') {
        match ext.to_ascii_lowercase().as_str() {
            "png" => return "png",
            "gif" => return "gif",
            "jpg" | "jpeg" => return "jpg",
            "webp" => return "webp",
            "bmp" => return "bmp",
            "svg" => return "svg",
            "pdf" => return "pdf",
            "html" | "htm" => return "html",
            "gmi" => return "gmi",
            "txt" => return "txt",
            "zip" => return "zip",
            "gz" => return "gz",
            "mp3" => return "mp3",
            "ogg" => return "ogg",
            "wav" => return "wav",
            "ppm" => return "ppm",
            _ => {}
        }
    }
    "bin"
}

/// Scale `img` cleanly to fit within `max_w x max_h` (preserving aspect ratio).
/// Small pixel-art images (< 96px) are integer-upscaled slightly so they remain crisp.
pub fn fit_image(img: &ImageData, max_w: u32, max_h: u32) -> ImageData {
    if !img.is_valid() || max_w == 0 || max_h == 0 {
        return img.clone();
    }
    let (sw, sh) = (img.w, img.h);
    let (dw, dh) = if sw > max_w || sh > max_h {
        let sx = max_w as f64 / sw as f64;
        let sy = max_h as f64 / sh as f64;
        let s = sx.min(sy);
        (
            ((sw as f64 * s).round() as u32).max(1),
            ((sh as f64 * s).round() as u32).max(1),
        )
    } else if sw < 96 && sh < 96 {
        let k = (160 / sw.max(sh).max(1)).clamp(1, 4);
        (sw * k, sh * k)
    } else {
        return img.clone();
    };
    let mut rgba = Vec::with_capacity((dw as usize) * (dh as usize) * 4);
    for y in 0..dh {
        let sy = ((u64::from(y) * u64::from(sh)) / u64::from(dh)).min(u64::from(sh - 1)) as usize;
        for x in 0..dw {
            let sx =
                ((u64::from(x) * u64::from(sw)) / u64::from(dw)).min(u64::from(sw - 1)) as usize;
            let off = (sy * (sw as usize) + sx) * 4;
            rgba.extend_from_slice(&img.rgba[off..off + 4]);
        }
    }
    ImageData {
        w: dw,
        h: dh,
        rgba,
    }
}

// ------------------------------------------------------------------ PPM / PGM (P2/P3/P5/P6)

fn pnm_next_token<'a>(b: &'a [u8], pos: &mut usize) -> Option<&'a [u8]> {
    while *pos < b.len() {
        let c = b[*pos];
        if c == b'#' {
            while *pos < b.len() && b[*pos] != b'\n' {
                *pos += 1;
            }
        } else if c.is_ascii_whitespace() {
            *pos += 1;
        } else {
            break;
        }
    }
    let start = *pos;
    while *pos < b.len() && !b[*pos].is_ascii_whitespace() && b[*pos] != b'#' {
        *pos += 1;
    }
    (*pos > start).then(|| &b[start..*pos])
}

pub fn parse_pnm(b: &[u8]) -> Option<ImageData> {
    let mut pos = 0;
    let magic = pnm_next_token(b, &mut pos)?;
    let w: u32 = std::str::from_utf8(pnm_next_token(b, &mut pos)?)
        .ok()?
        .parse()
        .ok()?;
    let h: u32 = std::str::from_utf8(pnm_next_token(b, &mut pos)?)
        .ok()?
        .parse()
        .ok()?;
    let maxv: u32 = std::str::from_utf8(pnm_next_token(b, &mut pos)?)
        .ok()?
        .parse()
        .ok()?;
    if w == 0 || h == 0 || w > MAX_EDGE || h > MAX_EDGE || maxv == 0 || maxv > 255 {
        return None;
    }
    let n = (w as usize).checked_mul(h as usize)?;
    let mut rgba = Vec::with_capacity(n * 4);
    let scale = |v: u32| -> u8 { ((v.min(maxv) * 255) / maxv) as u8 };
    match magic {
        b"P6" => {
            if *b.get(pos)? == b'\r' && b.get(pos + 1) == Some(&b'\n') {
                pos += 2;
            } else {
                pos += 1;
            }
            let data = b.get(pos..pos + n * 3)?;
            for px in data.chunks_exact(3) {
                rgba.extend_from_slice(&[
                    scale(u32::from(px[0])),
                    scale(u32::from(px[1])),
                    scale(u32::from(px[2])),
                    255,
                ]);
            }
        }
        b"P5" => {
            if *b.get(pos)? == b'\r' && b.get(pos + 1) == Some(&b'\n') {
                pos += 2;
            } else {
                pos += 1;
            }
            let data = b.get(pos..pos + n)?;
            for &g in data {
                let v = scale(u32::from(g));
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        b"P3" => {
            for _ in 0..n {
                let r: u32 = std::str::from_utf8(pnm_next_token(b, &mut pos)?)
                    .ok()?
                    .parse()
                    .ok()?;
                let g: u32 = std::str::from_utf8(pnm_next_token(b, &mut pos)?)
                    .ok()?
                    .parse()
                    .ok()?;
                let bl: u32 = std::str::from_utf8(pnm_next_token(b, &mut pos)?)
                    .ok()?
                    .parse()
                    .ok()?;
                rgba.extend_from_slice(&[scale(r), scale(g), scale(bl), 255]);
            }
        }
        b"P2" => {
            for _ in 0..n {
                let g: u32 = std::str::from_utf8(pnm_next_token(b, &mut pos)?)
                    .ok()?
                    .parse()
                    .ok()?;
                let v = scale(g);
                rgba.extend_from_slice(&[v, v, v, 255]);
            }
        }
        _ => return None,
    }
    Some(ImageData { w, h, rgba })
}

// ------------------------------------------------------------------ BMP (24/32-bit uncompressed)

pub fn parse_bmp(b: &[u8]) -> Option<ImageData> {
    if b.len() < 54 || &b[0..2] != b"BM" {
        return None;
    }
    let off = u32::from_le_bytes([b[10], b[11], b[12], b[13]]) as usize;
    let dib = u32::from_le_bytes([b[14], b[15], b[16], b[17]]);
    if dib < 40 {
        return None;
    }
    let wi = i32::from_le_bytes([b[18], b[19], b[20], b[21]]);
    let hi = i32::from_le_bytes([b[22], b[23], b[24], b[25]]);
    let planes = u16::from_le_bytes([b[26], b[27]]);
    let bpp = u16::from_le_bytes([b[28], b[29]]);
    let comp = u32::from_le_bytes([b[30], b[31], b[32], b[33]]);
    if wi <= 0 || hi == 0 || planes != 1 || comp != 0 || (bpp != 24 && bpp != 32) {
        return None;
    }
    let (w, h) = (wi as u32, hi.unsigned_abs());
    if w > MAX_EDGE || h > MAX_EDGE {
        return None;
    }
    let top_down = hi < 0;
    let bpp_bytes = (bpp / 8) as usize;
    let row_stride = ((w as usize) * bpp_bytes).div_ceil(4) * 4;
    let end = off.checked_add(row_stride.checked_mul(h as usize)?)?;
    if end > b.len() {
        return None;
    }
    let mut rgba = Vec::with_capacity((w as usize) * (h as usize) * 4);
    for y in 0..(h as usize) {
        let src_y = if top_down { y } else { (h as usize) - 1 - y };
        let row = &b[off + src_y * row_stride..off + (src_y + 1) * row_stride];
        for x in 0..(w as usize) {
            let p = x * bpp_bytes;
            let a = if bpp == 32 { row[p + 3] } else { 255 };
            rgba.extend_from_slice(&[row[p + 2], row[p + 1], row[p], a]);
        }
    }
    Some(ImageData { w, h, rgba })
}

// ------------------------------------------------------------------ GIF (GIF87a / GIF89a LZW)

pub fn parse_gif(b: &[u8]) -> Option<ImageData> {
    if b.len() < 13 || (&b[0..6] != b"GIF87a" && &b[0..6] != b"GIF89a") {
        return None;
    }
    let w = u16::from_le_bytes([b[6], b[7]]) as u32;
    let h = u16::from_le_bytes([b[8], b[9]]) as u32;
    if w == 0 || h == 0 || w > MAX_EDGE || h > MAX_EDGE {
        return None;
    }
    let packed = b[10];
    let has_gct = (packed & 0x80) != 0;
    let gct_entries = 1usize << ((packed & 0x07) + 1);
    let mut pos = 13usize;
    let gct = if has_gct {
        let bytes = gct_entries * 3;
        let tbl = b.get(pos..pos + bytes)?;
        pos += bytes;
        Some(tbl)
    } else {
        None
    };

    let mut transp_idx: Option<u8> = None;
    while pos < b.len() {
        let intro = b[pos];
        pos += 1;
        match intro {
            0x21 => {
                // Extension block
                let label = *b.get(pos)?;
                pos += 1;
                if label == 0xF9 {
                    // Graphic Control Extension
                    let sz = *b.get(pos)? as usize;
                    pos += 1;
                    let ext = b.get(pos..pos + sz)?;
                    if sz >= 4 && (ext[0] & 1) != 0 {
                        transp_idx = Some(ext[3]);
                    }
                    pos += sz;
                    // Skip terminator
                    if b.get(pos) == Some(&0) {
                        pos += 1;
                    }
                } else {
                    while let Some(&sz) = b.get(pos) {
                        pos += 1;
                        if sz == 0 {
                            break;
                        }
                        pos = pos.checked_add(sz as usize)?;
                        if pos > b.len() {
                            return None;
                        }
                    }
                }
            }
            0x2C => {
                // Image Descriptor (decode first frame)
                let desc = b.get(pos..pos + 9)?;
                pos += 9;
                let left = u16::from_le_bytes([desc[0], desc[1]]) as usize;
                let top = u16::from_le_bytes([desc[2], desc[3]]) as usize;
                let iw = u16::from_le_bytes([desc[4], desc[5]]) as usize;
                let ih = u16::from_le_bytes([desc[6], desc[7]]) as usize;
                let flags = desc[8];
                let has_lct = (flags & 0x80) != 0;
                let interlaced = (flags & 0x40) != 0;
                let lct = if has_lct {
                    let bytes = (1usize << ((flags & 0x07) + 1)) * 3;
                    let tbl = b.get(pos..pos + bytes)?;
                    pos += bytes;
                    Some(tbl)
                } else {
                    None
                };
                let palette = lct.or(gct)?;
                let min_code_size = *b.get(pos)? as usize;
                pos += 1;
                if !(2..=8).contains(&min_code_size) {
                    return None;
                }
                let mut lzw_data = Vec::new();
                while let Some(&sz) = b.get(pos) {
                    pos += 1;
                    if sz == 0 {
                        break;
                    }
                    lzw_data.extend_from_slice(b.get(pos..pos + sz as usize)?);
                    pos += sz as usize;
                }
                let expected = iw.checked_mul(ih)?;
                let indices = gif_lzw_decode(&lzw_data, min_code_size, expected)?;
                let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
                // Fill opaque background if not transparent
                if transp_idx.is_none() {
                    for px in rgba.chunks_exact_mut(4) {
                        px[3] = 255;
                    }
                }
                let row_map = |row: usize| -> usize {
                    if !interlaced {
                        return row;
                    }
                    let pass0 = ih.div_ceil(8);
                    let pass1 = ih.saturating_sub(4).div_ceil(8);
                    let pass2 = ih.saturating_sub(2).div_ceil(4);
                    if row < pass0 {
                        row * 8
                    } else if row < pass0 + pass1 {
                        4 + (row - pass0) * 8
                    } else if row < pass0 + pass1 + pass2 {
                        2 + (row - pass0 - pass1) * 4
                    } else {
                        1 + (row - pass0 - pass1 - pass2) * 2
                    }
                };
                for (idx_pos, &ci) in indices.iter().enumerate().take(expected) {
                    let x = left + (idx_pos % iw);
                    let y = top + row_map(idx_pos / iw);
                    if x >= w as usize || y >= h as usize {
                        continue;
                    }
                    let dst = (y * (w as usize) + x) * 4;
                    if transp_idx == Some(ci) {
                        rgba[dst..dst + 4].copy_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let po = (ci as usize) * 3;
                        if po + 2 < palette.len() {
                            rgba[dst] = palette[po];
                            rgba[dst + 1] = palette[po + 1];
                            rgba[dst + 2] = palette[po + 2];
                            rgba[dst + 3] = 255;
                        }
                    }
                }
                return Some(ImageData { w, h, rgba });
            }
            0x3B => break, // Trailer
            _ => return None,
        }
    }
    None
}

fn gif_lzw_decode(data: &[u8], min_code_size: usize, limit: usize) -> Option<Vec<u8>> {
    let clear = 1usize << min_code_size;
    let eoi = clear + 1;
    let mut code_size = min_code_size + 1;
    let mut bit_pos = 0usize;
    let total_bits = data.len() * 8;
    let read_code = |bp: &mut usize, sz: usize| -> Option<usize> {
        if *bp + sz > total_bits {
            return None;
        }
        let mut v = 0usize;
        for i in 0..sz {
            let byte = data[(*bp + i) / 8];
            let bit = (byte >> ((*bp + i) % 8)) & 1;
            v |= (bit as usize) << i;
        }
        *bp += sz;
        Some(v)
    };

    let mut prefix = [0u16; 4096];
    let mut suffix = [0u8; 4096];
    let mut next_code = eoi + 1;
    let mut prev: Option<usize> = None;
    let mut out = Vec::with_capacity(limit.min(65536));
    let mut stack = Vec::with_capacity(256);

    while let Some(code) = read_code(&mut bit_pos, code_size) {
        if code == clear {
            code_size = min_code_size + 1;
            next_code = eoi + 1;
            prev = None;
            continue;
        }
        if code == eoi {
            break;
        }
        let mut cur = code;
        stack.clear();
        if cur >= next_code {
            if cur > next_code {
                return None;
            }
            let p = prev?;
            let first = first_byte(p, clear, &prefix, &suffix);
            stack.push(first);
            cur = p;
        }
        let mut guard = 0usize;
        while cur >= clear {
            if guard >= 4096 {
                return None;
            }
            guard += 1;
            stack.push(suffix[cur]);
            cur = prefix[cur] as usize;
        }
        let first_char = cur as u8;
        stack.push(first_char);
        for &b in stack.iter().rev() {
            if out.len() >= limit {
                return Some(out);
            }
            out.push(b);
        }
        if let Some(p) = prev {
            if next_code < 4096 {
                prefix[next_code] = p as u16;
                suffix[next_code] = first_char;
                next_code += 1;
                if next_code == (1usize << code_size) && code_size < 12 {
                    code_size += 1;
                }
            }
        }
        prev = Some(code);
    }
    Some(out)
}

fn first_byte(mut code: usize, clear: usize, prefix: &[u16; 4096], suffix: &[u8; 4096]) -> u8 {
    let mut guard = 0usize;
    while code >= clear && guard < 4096 {
        guard += 1;
        code = prefix[code] as usize;
    }
    if code < clear {
        code as u8
    } else {
        suffix[code.min(4095)]
    }
}

// ------------------------------------------------------------------ PNG (DEFLATE + filters)

fn inflate(data: &[u8], limit: usize) -> Option<Vec<u8>> {
    struct Bits<'a> {
        d: &'a [u8],
        pos: usize,
        bit: u8,
    }
    impl Bits<'_> {
        fn get(&mut self, n: u32) -> Option<u32> {
            let mut v = 0u32;
            for i in 0..n {
                let b = *self.d.get(self.pos)?;
                v |= u32::from((b >> self.bit) & 1) << i;
                self.bit += 1;
                if self.bit == 8 {
                    self.bit = 0;
                    self.pos += 1;
                }
            }
            Some(v)
        }
    }
    struct Huff {
        count: [u16; 16],
        sym: Vec<u16>,
    }
    fn build(lens: &[u8]) -> Huff {
        let mut count = [0u16; 16];
        for &l in lens {
            if (l as usize) < 16 {
                count[l as usize] += 1;
            }
        }
        count[0] = 0;
        let mut offs = [0u16; 16];
        for i in 1..16 {
            offs[i] = offs[i - 1] + count[i - 1];
        }
        let mut sym = vec![0u16; lens.len()];
        for (s, &l) in lens.iter().enumerate() {
            if l != 0 && (l as usize) < 16 {
                sym[offs[l as usize] as usize] = s as u16;
                offs[l as usize] += 1;
            }
        }
        Huff { count, sym }
    }
    fn decode(b: &mut Bits, h: &Huff) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= b.get(1)? as i32;
            let c = h.count[len] as i32;
            if code - c < first {
                return h.sym.get((index + (code - first)) as usize).copied();
            }
            index += c;
            first = (first + c) << 1;
            code <<= 1;
        }
        None
    }
    const LBASE: [u16; 29] = [
        3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
        131, 163, 195, 227, 258,
    ];
    const LEXT: [u8; 29] = [
        0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
    ];
    const DBASE: [u16; 30] = [
        1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
        2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
    ];
    const DEXT: [u8; 30] = [
        0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
        13, 13,
    ];
    let mut b = Bits {
        d: data,
        pos: 0,
        bit: 0,
    };
    let mut out = Vec::new();
    loop {
        let last = b.get(1)?;
        match b.get(2)? {
            0 => {
                if b.bit != 0 {
                    b.bit = 0;
                    b.pos += 1;
                }
                let n = u16::from_le_bytes([*b.d.get(b.pos)?, *b.d.get(b.pos + 1)?]) as usize;
                let blk = b.d.get(b.pos + 4..b.pos + 4 + n)?;
                if out.len() + n > limit {
                    return None;
                }
                out.extend_from_slice(blk);
                b.pos += 4 + n;
            }
            t @ (1 | 2) => {
                let (lit, dist) = if t == 1 {
                    let mut l = [8u8; 288];
                    l[144..256].fill(9);
                    l[256..280].fill(7);
                    (build(&l), build(&[5u8; 30]))
                } else {
                    let nlen = b.get(5)? as usize + 257;
                    let ndist = b.get(5)? as usize + 1;
                    let ncode = b.get(4)? as usize + 4;
                    const ORDER: [usize; 19] = [
                        16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15,
                    ];
                    let mut cl = [0u8; 19];
                    for &o in &ORDER[..ncode] {
                        cl[o] = b.get(3)? as u8;
                    }
                    let clh = build(&cl);
                    let mut lens = Vec::with_capacity(nlen + ndist);
                    while lens.len() < nlen + ndist {
                        let s = decode(&mut b, &clh)?;
                        let (v, rep) = match s {
                            0..=15 => (s as u8, 1),
                            16 => (*lens.last()?, 3 + b.get(2)? as usize),
                            17 => (0, 3 + b.get(3)? as usize),
                            _ => (0, 11 + b.get(7)? as usize),
                        };
                        lens.resize(lens.len() + rep, v);
                    }
                    if lens.len() > nlen + ndist {
                        return None;
                    }
                    (build(&lens[..nlen]), build(&lens[nlen..]))
                };
                loop {
                    let s = decode(&mut b, &lit)? as usize;
                    if s < 256 {
                        out.push(s as u8);
                    } else if s == 256 {
                        break;
                    } else {
                        let s = s - 257;
                        let len = *LBASE.get(s)? as usize + b.get(*LEXT.get(s)? as u32)? as usize;
                        let d = decode(&mut b, &dist)? as usize;
                        let dd = *DBASE.get(d)? as usize + b.get(*DEXT.get(d)? as u32)? as usize;
                        if dd > out.len() {
                            return None;
                        }
                        for _ in 0..len {
                            out.push(out[out.len() - dd]);
                        }
                    }
                    if out.len() > limit {
                        return None;
                    }
                }
            }
            _ => return None,
        }
        if last == 1 {
            return Some(out);
        }
    }
}

pub fn parse_png(b: &[u8]) -> Option<ImageData> {
    if b.get(..8)? != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let (mut pos, mut hdr, mut plte, mut trns) = (8, None, Vec::new(), Vec::new());
    let mut idat = Vec::new();
    while let Some(h) = b.get(pos..pos + 8) {
        let len = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
        let data = b.get(pos + 8..pos + 8 + len)?;
        match &h[4..8] {
            b"IHDR" => hdr = Some(data.to_vec()),
            b"PLTE" => plte = data.to_vec(),
            b"tRNS" => trns = data.to_vec(),
            b"IDAT" => idat.extend_from_slice(data),
            b"IEND" => break,
            _ => {}
        }
        pos += 12 + len;
    }
    let hdr = hdr.filter(|h| h.len() == 13)?;
    let w = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let h = u32::from_be_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
    let (depth, ctype, interlace) = (hdr[8] as usize, hdr[9], hdr[12]);
    let chans = match ctype {
        0 | 3 => 1,
        2 => 3,
        4 => 2,
        6 => 4,
        _ => return None,
    };
    if w == 0 || h == 0 || w > MAX_EDGE || h > MAX_EDGE || interlace != 0 {
        return None;
    }
    if !matches!(depth, 1 | 2 | 4 | 8 | 16) || (ctype == 3 && plte.is_empty()) {
        return None;
    }
    let (wu, hu) = (w as usize, h as usize);
    let bpp = (chans * depth).div_ceil(8);
    let stride = (wu * chans * depth).div_ceil(8);
    let raw = inflate(idat.get(2..)?, (stride + 1) * hu)?;
    if raw.len() < (stride + 1) * hu {
        return None;
    }
    let mut cur = vec![0u8; stride];
    let mut prev = vec![0u8; stride];
    let mut rgba = Vec::with_capacity(wu * hu * 4);
    for y in 0..hu {
        let line = &raw[y * (stride + 1)..(y + 1) * (stride + 1)];
        cur.copy_from_slice(&line[1..]);
        for i in 0..stride {
            let a = if i >= bpp { cur[i - bpp] as i32 } else { 0 };
            let up = prev[i] as i32;
            let c = if i >= bpp { prev[i - bpp] as i32 } else { 0 };
            let add = match line[0] {
                0 => 0,
                1 => a,
                2 => up,
                3 => (a + up) / 2,
                4 => {
                    let p = a + up - c;
                    let (pa, pb, pc) = ((p - a).abs(), (p - up).abs(), (p - c).abs());
                    if pa <= pb && pa <= pc {
                        a
                    } else if pb <= pc {
                        up
                    } else {
                        c
                    }
                }
                _ => return None,
            };
            cur[i] = cur[i].wrapping_add(add as u8);
        }
        prev.copy_from_slice(&cur);
        for x in 0..wu {
            let sample = |k: usize| -> u8 {
                let idx = x * chans + k;
                if depth == 8 {
                    cur[idx]
                } else if depth == 16 {
                    cur[idx * 2]
                } else {
                    let per = 8 / depth;
                    let shift = 8 - depth * ((idx % per) + 1);
                    let mask = (1u8 << depth) - 1;
                    let v = (cur[idx / per] >> shift) & mask;
                    if ctype == 3 {
                        v
                    } else {
                        ((u16::from(v) * 255) / u16::from(mask)) as u8
                    }
                }
            };
            match ctype {
                0 => {
                    let g = sample(0);
                    rgba.extend_from_slice(&[g, g, g, 255]);
                }
                2 => rgba.extend_from_slice(&[sample(0), sample(1), sample(2), 255]),
                3 => {
                    let i = sample(0) as usize;
                    let po = i * 3;
                    if po + 2 >= plte.len() {
                        return None;
                    }
                    let a = trns.get(i).copied().unwrap_or(255);
                    rgba.extend_from_slice(&[plte[po], plte[po + 1], plte[po + 2], a]);
                }
                4 => {
                    let g = sample(0);
                    rgba.extend_from_slice(&[g, g, g, sample(1)]);
                }
                6 => rgba.extend_from_slice(&[sample(0), sample(1), sample(2), sample(3)]),
                _ => return None,
            }
        }
    }
    Some(ImageData { w, h, rgba })
}

// ------------------------------------------------------------------ Built-in sample images

/// Generate a crisp 24-bit BMP banner for the built-in local Gemini capsule.
pub fn sample_capsule_bmp() -> Vec<u8> {
    let (w, h) = (260u32, 92u32);
    let row_stride = ((w as usize) * 3).div_ceil(4) * 4;
    let img_bytes = row_stride * (h as usize);
    let file_size = 54 + img_bytes;
    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&[0u8; 24]);

    for y in (0..h).rev() {
        let mut row = vec![0u8; row_stride];
        for x in 0..w {
            let fx = x as f32 / w as f32;
            let fy = y as f32 / h as f32;
            // Deep twilight sky + concentric orbital rings + glowing capsule node
            let mut r = (18.0 + fx * 30.0) as u8;
            let mut g = (32.0 + (1.0 - fy) * 58.0) as u8;
            let mut b = (72.0 + fx * 110.0) as u8;
            let dx = x as f32 - 64.0;
            let dy = y as f32 - 46.0;
            let d = (dx * dx + dy * dy).sqrt();
            if d < 18.0 {
                r = 56;
                g = 189;
                b = 248;
            } else if (d - 28.0).abs() < 1.8 || (d - 38.0).abs() < 1.3 {
                r = 186;
                g = 230;
                b = 253;
            }
            // Secondary orbital nodes
            for &(nx, ny, nr, col) in &[
                (150.0f32, 32.0f32, 9.0f32, (16u8, 185u8, 129u8)),
                (212.0, 58.0, 11.0, (245, 158, 11)),
                (176.0, 68.0, 7.0, (167, 139, 250)),
            ] {
                let nd = ((x as f32 - nx).powi(2) + (y as f32 - ny).powi(2)).sqrt();
                if nd < nr {
                    (r, g, b) = col;
                }
            }
            if x < 2 || x + 2 >= w || y < 2 || y + 2 >= h {
                (r, g, b) = (100, 116, 139);
            }
            let p = (x as usize) * 3;
            row[p] = b;
            row[p + 1] = g;
            row[p + 2] = r;
        }
        out.extend_from_slice(&row);
    }
    out
}

/// Generate a valid uncompressed GIF89a icon (32x32 Gopher badge) for `gopher://capsule.local/g/logo.gif`.
pub fn sample_gopher_gif() -> Vec<u8> {
    let (w, h) = (32usize, 32usize);
    // 4-color palette (2-bit min_code_size = 2):
    // 0: slate bg, 1: teal globe, 2: sky highlight, 3: warm gold ring
    let mut out = Vec::new();
    out.extend_from_slice(b"GIF89a");
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push(0x91); // GCT flag, 2 bits/pixel (4 entries)
    out.push(0); // bg
    out.push(0); // aspect
    out.extend_from_slice(&[
        15, 23, 42, // 0
        13, 148, 136, // 1
        56, 189, 248, // 2
        251, 191, 36, // 3
    ]);
    // Image descriptor
    out.push(0x2C);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(w as u16).to_le_bytes());
    out.extend_from_slice(&(h as u16).to_le_bytes());
    out.push(0); // no LCT, non-interlaced

    // Emit literal codes with periodic CLEAR (code 4) so code_size stays 3 bits!
    out.push(2); // LZW min_code_size = 2 -> clear=4, eoi=5, code_size=3
    let mut bits: Vec<u8> = Vec::new();
    let mut acc = 0u32;
    let mut nbits = 0u32;
    let mut push_code = |code: u32| {
        acc |= code << nbits;
        nbits += 3;
        while nbits >= 8 {
            bits.push((acc & 0xFF) as u8);
            acc >>= 8;
            nbits -= 8;
        }
    };
    push_code(4); // CLEAR
    let mut since_clear = 0u32;
    for y in 0..h {
        for x in 0..w {
            let dx = x as f32 - 15.5;
            let dy = y as f32 - 15.5;
            let d = (dx * dx + dy * dy).sqrt();
            let px = if d < 6.0 && dx < 0.0 && dy < 0.0 {
                2
            } else if d < 10.5 {
                1
            } else if (d - 13.0).abs() < 1.4 {
                3
            } else {
                0
            };
            push_code(px);
            since_clear += 1;
            if since_clear >= 2 {
                push_code(4); // keep table below 8 so width stays 3 bits
                since_clear = 0;
            }
        }
    }
    push_code(5); // EOI
    if nbits > 0 {
        bits.push((acc & 0xFF) as u8);
    }
    for chunk in bits.chunks(255) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0); // block terminator
    out.push(0x3B); // GIF trailer
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_builtin_bmp_and_gif_and_ppm() {
        let bmp = sample_capsule_bmp();
        let (img_b, fmt_b) = decode_image(&bmp).expect("decode sample BMP");
        assert_eq!(fmt_b, "BMP");
        assert_eq!((img_b.w, img_b.h), (260, 92));
        assert!(img_b.is_valid());

        let gif = sample_gopher_gif();
        let (img_g, fmt_g) = decode_image(&gif).expect("decode sample GIF");
        assert_eq!(fmt_g, "GIF");
        assert_eq!((img_g.w, img_g.h), (32, 32));
        assert!(img_g.is_valid());

        let ppm = b"P6\n2 2\n255\n\xff\x00\x00\x00\xff\x00\x00\x00\xff\xff\xff\xff";
        let (img_p, fmt_p) = decode_image(ppm).expect("decode PPM");
        assert_eq!(fmt_p, "PNM");
        assert_eq!((img_p.w, img_p.h), (2, 2));
        assert_eq!(&img_p.rgba[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn rejects_garbage_cleanly() {
        assert!(decode_image(b"not an image").is_none());
        assert_eq!(guess_extension("https://example.com/doc.pdf", b"%PDF-1.7"), "pdf");
    }
}
