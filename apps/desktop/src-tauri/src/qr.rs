//! 配对二维码
//!
//! 手机扫码即可连接，不必手输 IP。
//! 二维码内容是一个 URI，手机端解析后直接连：
//!
//! ```text
//! linkcast://connect?host=192.168.1.10&port=47120&code=123456&name=DESKTOP-ABC
//! ```

use linkcast_core::protocol::SIGNALING_PORT;

/// 生成配对 URI。
pub fn pairing_uri(ip: &str, port: u16, code: &str, name: &str) -> String {
    format!(
        "linkcast://connect?host={}&port={}&code={}&name={}",
        ip,
        port,
        code,
        url_encode(name)
    )
}

/// 用连接信息生成二维码（返回 SVG 字符串，前端直接渲染）。
///
/// 用 SVG 而不生成位图，是因为前端渲染更清晰、体积更小。
pub fn pairing_qr_svg(uri: &str) -> anyhow::Result<String> {
    use qrcode::render::svg;
    use qrcode::QrCode;

    let code = QrCode::new(uri.as_bytes())?;
    let image = code
        .render::<svg::Color>()
        .min_dimensions(240, 240)
        .dark_color(svg::Color("#111827"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(image)
}

/// 由本机 IP + 配对码生成二维码 SVG。
pub fn build_pairing_svg(ip: &str, code: &str, device_name: &str) -> anyhow::Result<(String, String)> {
    let uri = pairing_uri(ip, SIGNALING_PORT, code, device_name);
    let svg = pairing_qr_svg(&uri)?;
    Ok((uri, svg))
}

/// 最小的 URL 编码，处理设备名里的中文与空格。
fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            b' ' => out.push_str("%20"),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

/// 解析配对 URI（手机端用）。
#[derive(Debug, Clone, PartialEq)]
pub struct PairingInfo {
    pub host: String,
    pub port: u16,
    pub code: String,
    pub name: String,
}

pub fn parse_pairing_uri(uri: &str) -> anyhow::Result<PairingInfo> {
    let rest = uri
        .strip_prefix("linkcast://connect?")
        .ok_or_else(|| anyhow::anyhow!("不是传声猫配对链接"))?;

    let mut host = None;
    let mut port = SIGNALING_PORT;
    let mut code = String::new();
    let mut name = String::new();

    for pair in rest.split('&') {
        let mut kv = pair.splitn(2, '=');
        let k = kv.next().unwrap_or("");
        let v = kv.next().unwrap_or("");
        match k {
            "host" => host = Some(url_decode(v)),
            "port" => port = v.parse().unwrap_or(SIGNALING_PORT),
            "code" => code = v.to_string(),
            "name" => name = url_decode(v),
            _ => {}
        }
    }

    Ok(PairingInfo {
        host: host.ok_or_else(|| anyhow::anyhow!("配对链接缺少 host"))?,
        port,
        code,
        name,
    })
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
            if let Ok(b) = u8::from_str_radix(hex, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uri_roundtrip() {
        let uri = pairing_uri("192.168.1.10", 47120, "123456", "我的电脑 DESKTOP");
        let info = parse_pairing_uri(&uri).unwrap();
        assert_eq!(info.host, "192.168.1.10");
        assert_eq!(info.port, 47120);
        assert_eq!(info.code, "123456");
        assert_eq!(info.name, "我的电脑 DESKTOP");
    }

    #[test]
    fn rejects_bad_uri() {
        assert!(parse_pairing_uri("http://example.com").is_err());
    }

    #[test]
    fn generates_svg() {
        let uri = pairing_uri("192.168.1.10", 47120, "123456", "PC");
        let svg = pairing_qr_svg(&uri).unwrap();
        assert!(svg.contains("<svg"));
        assert!(svg.len() > 100);
    }

    #[test]
    fn url_encode_chinese() {
        let encoded = url_encode("电脑A");
        assert!(!encoded.contains('电'));
        assert!(encoded.contains('%'));
    }
}
