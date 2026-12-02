use anyhow::{Context, Result, bail, ensure};
use eframe::egui::{
    self, Color32, FontData, FontDefinitions, FontFamily, Mesh, Painter, Pos2, Rect, Shape, Stroke,
    pos2, vec2,
};
use std::{
    io::Write,
    process::{Command, Stdio},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

pub const BACKGROUND: Color32 = Color32::from_rgb(9, 8, 20);
pub const PANEL: Color32 = Color32::from_rgb(18, 16, 35);
pub const ELEVATED: Color32 = Color32::from_rgb(28, 24, 51);
pub const EDGE: Color32 = Color32::from_rgb(53, 45, 84);
pub const PAPER: Color32 = Color32::from_rgb(246, 244, 252);
pub const SOFT: Color32 = Color32::from_rgb(174, 166, 204);
pub const TEAL: Color32 = Color32::from_rgb(120, 238, 221);
pub const VIOLET: Color32 = Color32::from_rgb(178, 153, 255);

pub fn window_icon() -> Result<egui::IconData> {
    let asset = image::load_from_memory_with_format(
        include_bytes!("../assets/beforeline-icon.png"),
        image::ImageFormat::Png,
    )?;
    let rgba = asset.thumbnail(64, 64).into_rgba8();
    Ok(egui::IconData {
        width: rgba.width(),
        height: rgba.height(),
        rgba: rgba.into_raw(),
    })
}

pub fn install_fonts(context: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    fonts.font_data.insert(
        "space-grotesk".into(),
        Arc::new(FontData::from_static(include_bytes!(
            "../assets/SpaceGrotesk.ttf"
        ))),
    );
    fonts
        .families
        .entry(FontFamily::Proportional)
        .or_default()
        .insert(0, "space-grotesk".into());
    context.set_fonts(fonts);
}

pub fn field(painter: &Painter, rect: Rect, phase: f32, brightness: f32) {
    if !rect.is_positive() {
        return;
    }
    let painter = painter.with_clip_rect(rect);
    let (columns, rows) = (20, 12);
    let mut mesh = Mesh::default();
    for row in 0..=rows {
        for column in 0..=columns {
            let x = column as f32 / columns as f32;
            let y = row as f32 / rows as f32;
            let core = gaussian(x, y, 0.82, 0.52, 0.30, 0.57);
            let band = gaussian(x, y, 0.51, 0.88, 0.50, 0.25);
            let teal = gaussian(x, y, 1.04, -0.18, 0.34, 0.63);
            let glow = brightness;
            let color = Color32::from_rgb(
                (9.0 + glow * (34.0 * core + 12.0 * band)) as u8,
                (8.0 + glow * (16.0 * core + 6.0 * band + 22.0 * teal)) as u8,
                (20.0 + glow * (57.0 * core + 19.0 * band + 26.0 * teal)) as u8,
            );
            mesh.colored_vertex(rect.min + vec2(x * rect.width(), y * rect.height()), color);
        }
    }
    for row in 0..rows {
        for column in 0..columns {
            let top = row * (columns + 1) + column;
            let bottom = top + columns + 1;
            mesh.add_triangle(top, top + 1, bottom);
            mesh.add_triangle(top + 1, bottom + 1, bottom);
        }
    }
    painter.add(Shape::mesh(mesh));

    let count = ((rect.width() * rect.height()) / 2400.0).clamp(22.0, 260.0) as u32;
    for index in 1..=count {
        let x = noise(index.wrapping_mul(1289));
        let y = noise(index.wrapping_mul(457));
        let size = noise(index.wrapping_mul(2153));
        let point = rect.min + vec2(x * rect.width(), y * rect.height());
        let twinkle = 0.80 + 0.20 * ((phase * (0.32 + size) + x * 31.0).sin() * 0.5 + 0.5);
        let alpha = ((24.0 + size.powi(5) * 128.0) * twinkle * brightness) as u8;
        let color = if index % 5 == 0 {
            Color32::from_rgba_unmultiplied(122, 218, 244, alpha)
        } else {
            Color32::from_rgba_unmultiplied(217, 202, 255, alpha)
        };
        painter.circle_filled(point, 0.38 + size.powi(4) * 1.05, color);
        if size > 0.985 && brightness >= 0.8 {
            flare(&painter, point, 4.0, color);
        }
    }
}

fn noise(mut seed: u32) -> f32 {
    seed ^= seed >> 16;
    seed = seed.wrapping_mul(0x7feb_352d);
    seed ^= seed >> 15;
    seed = seed.wrapping_mul(0x846c_a68b);
    ((seed ^ (seed >> 16)) >> 8) as f32 / 16_777_216.0
}

fn gaussian(x: f32, y: f32, cx: f32, cy: f32, rx: f32, ry: f32) -> f32 {
    (-(((x - cx) / rx).powi(2) + ((y - cy) / ry).powi(2))).exp()
}

pub fn flare(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    painter.line_segment(
        [center - vec2(size, 0.0), center + vec2(size, 0.0)],
        Stroke::new(0.75, color),
    );
    painter.line_segment(
        [center - vec2(0.0, size), center + vec2(0.0, size)],
        Stroke::new(0.75, color),
    );
    painter.circle_filled(center, size * 0.27, color);
}

pub fn orbit(painter: &Painter, center: Pos2, radius: f32, phase: f32) {
    if radius <= 3.0 {
        return;
    }
    for step in (1..=12).rev() {
        let fraction = step as f32 / 12.0;
        painter.circle_filled(
            center,
            radius * fraction * 1.26,
            Color32::from_rgba_unmultiplied(139, 88, 245, (6.0 * (1.0 - fraction) + 2.0) as u8),
        );
    }
    for (scale, height, angle, alpha) in [
        (0.80, 0.91, 0.05, 90),
        (1.07, 0.48, -0.43, 126),
        (1.29, 0.55, 0.39, 80),
        (1.49, 0.64, -0.11, 54),
    ] {
        let points = (0..=68).map(|step| {
            orbital_position(
                center,
                radius * scale,
                height,
                angle,
                step as f32 * std::f32::consts::TAU / 68.0,
            )
        });
        painter.add(Shape::line(
            points.collect(),
            Stroke::new(0.85, Color32::from_rgba_unmultiplied(184, 161, 255, alpha)),
        ));
    }
    painter.circle_filled(center, radius * 0.33, Color32::from_rgb(24, 20, 48));
    painter.circle_stroke(center, radius * 0.33, Stroke::new(1.0, VIOLET));
    painter.circle_stroke(
        center,
        radius * 0.44,
        Stroke::new(1.0, Color32::from_rgba_unmultiplied(116, 235, 220, 85)),
    );
    flare(painter, center, radius * 0.20, TEAL);
    let satellite = orbital_position(center, radius * 1.07, 0.48, -0.43, phase * 0.56 + 4.2);
    painter.circle_filled(
        satellite,
        6.5,
        Color32::from_rgba_unmultiplied(93, 239, 225, 24),
    );
    flare(painter, satellite, 4.6, TEAL);
    let outer = orbital_position(center, radius * 1.49, 0.64, -0.11, 1.7 - phase * 0.27);
    painter.circle_filled(outer, 2.1, VIOLET);
}

fn orbital_position(center: Pos2, radius: f32, height: f32, angle: f32, position: f32) -> Pos2 {
    let (sin, cos) = angle.sin_cos();
    let x = radius * position.cos();
    let y = radius * height * position.sin();
    pos2(center.x + x * cos - y * sin, center.y + x * sin + y * cos)
}

pub fn speak(text: &str) -> Result<()> {
    let mut process = voice_command();
    let mut child = process
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context(if cfg!(target_os = "linux") {
            "Start the system voice. Install espeak-ng to enable speech."
        } else {
            "Start the system voice"
        })?;
    let text: String = text.chars().take(800).collect();
    if let Some(mut input) = child.stdin.take()
        && let Err(error) = input.write_all(text.as_bytes())
    {
        drop(input);
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("Send the answer to the system voice");
    }
    let deadline = Instant::now() + Duration::from_secs(90);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait()? {
            ensure!(
                status.success(),
                "The system voice could not read this answer."
            );
            return Ok(());
        }
        thread::sleep(Duration::from_millis(60));
    }
    let _ = child.kill();
    let _ = child.wait();
    bail!("The system voice timed out.")
}

#[cfg(windows)]
fn voice_command() -> Command {
    use std::os::windows::process::CommandExt;
    let executable = std::env::var_os("SystemRoot")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(r"C:\Windows"))
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let mut command = Command::new(executable);
    command.creation_flags(0x0800_0000).args(["-NoProfile", "-NonInteractive", "-Command",
        "$ErrorActionPreference = 'Stop'; [Console]::InputEncoding = [Text.UTF8Encoding]::new($false); $voice = New-Object -ComObject SAPI.SpVoice; [void]$voice.Speak([Console]::In.ReadToEnd(), 16)"]);
    command
}

#[cfg(target_os = "macos")]
fn voice_command() -> Command {
    let mut command = Command::new("/usr/bin/say");
    command.args(["-f", "/dev/stdin"]);
    command
}

#[cfg(not(any(windows, target_os = "macos")))]
fn voice_command() -> Command {
    let mut command = Command::new("/usr/bin/espeak-ng");
    command.arg("--stdin");
    command
}
