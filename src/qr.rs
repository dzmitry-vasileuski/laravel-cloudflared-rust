use qrcode::{Color, EcLevel, QrCode};

const MARGIN: usize = 1;

pub(crate) fn render(url: &str) -> laravel::Result<String> {
    let code = QrCode::with_error_correction_level(compact(url), EcLevel::M)
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    let width = code.width();
    let colors = code.to_colors();
    let size = width + MARGIN * 2;
    let light = |x: usize, y: usize| {
        let inside = (MARGIN..MARGIN + width).contains(&x) && (MARGIN..MARGIN + width).contains(&y);
        !inside || colors[(y - MARGIN) * width + (x - MARGIN)] == Color::Light
    };

    let mut lines = Vec::new();
    for y in (0..size).step_by(2) {
        let line: String = (0..size)
            .map(|x| match (light(x, y), y + 1 < size && light(x, y + 1)) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            })
            .collect();
        lines.push(line);
    }
    Ok(lines.join("\n"))
}

fn compact(url: &str) -> String {
    url.to_ascii_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quick_tunnel_address_fits_a_version_3_code_with_a_thin_border() {
        let qr = render("https://prefer-stream-antivirus-loans.trycloudflare.com").expect("a code");
        let lines: Vec<&str> = qr.lines().collect();

        assert_eq!(lines.len(), 16);
        assert!(lines.iter().all(|line| line.chars().count() == 31), "{qr}");
    }

    #[test]
    fn the_address_is_uppercased_to_fit_the_compact_alphanumeric_mode() {
        assert_eq!(
            compact("https://a-b.trycloudflare.com"),
            "HTTPS://A-B.TRYCLOUDFLARE.COM"
        );
    }
}
