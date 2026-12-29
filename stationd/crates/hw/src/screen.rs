//! How frames get to the LEDs of each kind.

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::pattern::Color;

pub trait Led: Send {
    fn write(&mut self, frame: &[Color]) -> io::Result<()>;
}

/// A framebuffer which the kernel's trigger copies to the LEDs. Writing an
/// LED's brightness instead would detach it from that trigger.
pub struct Framebuffer {
    path: PathBuf,
    file: Option<File>,
}

impl Framebuffer {
    pub fn new(path: &str) -> Self {
        Self {
            path: path.into(),
            file: None,
        }
    }
}

impl Led for Framebuffer {
    fn write(&mut self, frame: &[Color]) -> io::Result<()> {
        let mut file = match self.file.take() {
            Some(file) => file,
            None => OpenOptions::new().write(true).open(&self.path)?,
        };
        let bytes: Vec<u8> = frame.iter().flat_map(|[r, g, b]| [*b, *g, *r]).collect();
        file.seek(SeekFrom::Start(0))?;
        file.write_all(&bytes)?;
        self.file = Some(file);
        Ok(())
    }
}

/// A brightness file for each color of each LED.
pub struct Sysfs {
    /// Each with what was last written to it.
    files: Vec<(PathBuf, Option<u8>)>,
}

impl Sysfs {
    /// `name` is that of an LED, with `{color}` and `{n}`, counted from one.
    pub fn new(root: &Path, name: &str, count: usize) -> Self {
        let file = |n: usize, color| {
            let name = name
                .replace("{color}", color)
                .replace("{n}", &n.to_string());
            (root.join(name).join("brightness"), None)
        };
        let files = (1..=count)
            .flat_map(|n| ["red", "green", "blue"].map(|color| file(n, color)))
            .collect();
        Self { files }
    }
}

impl Led for Sysfs {
    fn write(&mut self, frame: &[Color]) -> io::Result<()> {
        for ((path, written), value) in self.files.iter_mut().zip(frame.as_flattened()) {
            if *written != Some(*value) {
                *written = None;
                std::fs::write(path, format!("{value}\n"))?;
                *written = Some(*value);
            }
        }
        Ok(())
    }
}

/// Corrects colors for the paint of the body.
#[derive(serde::Deserialize)]
pub struct Matrix {
    matrix: [[f64; 3]; 3],
}

impl Matrix {
    pub fn load(path: &Path) -> io::Result<Self> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }

    pub fn apply(&self, color: Color) -> Color {
        let [r, g, b] = color.map(f64::from);
        self.matrix
            .map(|m| (m[0] * r + m[1] * g + m[2] * b).round() as u8)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use stationd_helpers::testing::temp_dir;

    #[test]
    fn a_framebuffer_takes_blue_first() {
        let dir = temp_dir("fb");
        let fb = dir.join("fb0");
        let mut screen = Framebuffer::new(fb.to_str().unwrap());
        assert!(screen.write(&[[1, 2, 3]]).is_err(), "never made by a write");
        std::fs::write(&fb, [9; 6]).unwrap();
        screen.write(&[[1, 2, 3], [4, 5, 6]]).unwrap();
        screen.write(&[[1, 2, 3], [7, 8, 9]]).unwrap();
        assert_eq!(std::fs::read(&fb).unwrap(), [3, 2, 1, 9, 8, 7]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn each_color_goes_to_its_file_once() {
        let dir = temp_dir("sysfs");
        let file = |color, n| dir.join(format!("{color}-{n}")).join("brightness");
        for n in 1..=2 {
            for color in ["red", "green", "blue"] {
                std::fs::create_dir_all(file(color, n).parent().unwrap()).unwrap();
            }
        }
        let read = |color, n| std::fs::read_to_string(file(color, n)).unwrap();
        let mut screen = Sysfs::new(&dir, "{color}-{n}", 2);
        screen.write(&[[200, 20, 10], [0, 0, 255]]).unwrap();
        assert_eq!(
            (read("red", 1), read("green", 1)),
            ("200\n".into(), "20\n".into())
        );
        assert_eq!(
            (read("green", 2), read("blue", 2)),
            ("0\n".into(), "255\n".into())
        );

        std::fs::write(file("red", 1), "touched").unwrap();
        screen.write(&[[200, 20, 0], [0, 0, 255]]).unwrap();
        assert_eq!(
            (read("red", 1), read("blue", 1)),
            ("touched".into(), "0\n".into())
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_matrix_mixes_colors_within_a_byte() {
        let text = r#"{"matrix": [[0.5, 0, 0], [0, 1, 0.1], [2, 0, 1]]}"#;
        let m: Matrix = serde_json::from_str(text).unwrap();
        assert_eq!(m.apply([200, 20, 100]), [100, 30, 255]);
    }
}
