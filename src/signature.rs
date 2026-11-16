//! A handwritten signature: drawn once, kept in a private file and stamped
//! onto pages as ordinary ink.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::persist::write_private_atomic;

/// Width in points that the full width of the signature pad stands for, so a
/// signature drawn across most of the pad lands at a usual signing size.
pub const PAD_WIDTH_POINTS: f64 = 200.0;
pub const MIN_SCALE: f64 = 0.3;
pub const MAX_SCALE: f64 = 4.0;
const MAX_STROKES: usize = 400;
const MAX_POINTS: usize = 40_000;
const MAX_EXTENT: f64 = 2000.0;

/// Pen strokes, each a run of points. A stroke of one point is a tap (a dot).
pub type Strokes = Vec<Vec<(f64, f64)>>;

/// Strokes in points, with the top-left corner of their bounds at the origin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Signature {
    pub width: f64,
    pub height: f64,
    pub strokes: Strokes,
}

impl Signature {
    /// Builds a signature from strokes drawn on a pad `pad_width` units wide.
    /// None when nothing usable was drawn.
    pub fn from_pad(strokes: &[Vec<(f64, f64)>], pad_width: f64) -> Option<Self> {
        if !pad_width.is_finite() || pad_width <= 0.0 {
            return None;
        }
        let unit = PAD_WIDTH_POINTS / pad_width;
        let strokes = strokes
            .iter()
            .map(|stroke| {
                stroke
                    .iter()
                    .filter(|(x, y)| x.is_finite() && y.is_finite())
                    .map(|(x, y)| (x * unit, y * unit))
                    .collect::<Vec<_>>()
            })
            .filter(|stroke| !stroke.is_empty())
            .collect::<Vec<_>>();
        let points = strokes.iter().flatten();
        let left = points.clone().map(|p| p.0).fold(f64::INFINITY, f64::min);
        let top = points.clone().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let right = points
            .clone()
            .map(|p| p.0)
            .fold(f64::NEG_INFINITY, f64::max);
        let bottom = points.map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        let signature = Self {
            width: right - left,
            height: bottom - top,
            strokes: strokes
                .into_iter()
                .map(|stroke| {
                    stroke
                        .into_iter()
                        .map(|(x, y)| (x - left, y - top))
                        .collect()
                })
                .collect(),
        };
        signature.validate().ok().map(|_| signature)
    }

    /// The strokes at `scale` with the centre of their bounds at `center`.
    pub fn placed(&self, center: (f64, f64), scale: f64) -> Strokes {
        let left = center.0 - self.width * scale / 2.0;
        let top = center.1 - self.height * scale / 2.0;
        self.strokes
            .iter()
            .map(|stroke| {
                stroke
                    .iter()
                    .map(|(x, y)| (left + x * scale, top + y * scale))
                    .collect()
            })
            .collect()
    }

    /// Where the centre goes so the whole signature stays on a page of
    /// `page` size: `wanted`, moved inwards when it would hang over an edge.
    pub fn center_on_page(&self, wanted: (f64, f64), scale: f64, page: (f64, f64)) -> (f64, f64) {
        let fit = |wanted: f64, size: f64, page: f64| {
            let half = size * scale / 2.0;
            if half * 2.0 >= page {
                page / 2.0
            } else {
                wanted.clamp(half, page - half)
            }
        };
        (
            fit(wanted.0, self.width, page.0),
            fit(wanted.1, self.height, page.1),
        )
    }

    fn validate(&self) -> Result<(), String> {
        let points = self.strokes.iter().map(Vec::len).sum::<usize>();
        let finite = |value: f64| value.is_finite() && (0.0..=MAX_EXTENT).contains(&value);
        if self.strokes.is_empty()
            || self.strokes.len() > MAX_STROKES
            || points > MAX_POINTS
            || self.strokes.iter().any(Vec::is_empty)
            || !finite(self.width)
            || !finite(self.height)
            || !self
                .strokes
                .iter()
                .flatten()
                .all(|(x, y)| finite(*x) && finite(*y))
        {
            return Err("the saved signature is not usable".into());
        }
        Ok(())
    }

    /// The saved signature, if there is one.
    pub fn load() -> Result<Option<Self>, String> {
        Self::load_from(&signature_path())
    }

    pub fn load_from(path: &Path) -> Result<Option<Self>, String> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(format!("read signature {}: {error}", path.display())),
        };
        let signature: Self = toml::from_str(&text)
            .map_err(|error| format!("parse signature {}: {error}", path.display()))?;
        signature
            .validate()
            .map_err(|error| format!("{}: {error}", path.display()))?;
        Ok(Some(signature))
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&signature_path())
    }

    /// Writes the signature readable by its owner only: it is as sensitive
    /// as the reading history kept next to it.
    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let dir = path
            .parent()
            .ok_or_else(|| format!("signature path {} has no parent", path.display()))?;
        fs::create_dir_all(dir)
            .map_err(|error| format!("create signature directory {}: {error}", dir.display()))?;
        let text = toml::to_string(self)
            .map_err(|error| format!("serialize signature {}: {error}", path.display()))?;
        write_private_atomic(path, text.as_bytes())
    }

    /// Removes the saved signature. Not having one is not an error.
    pub fn forget() -> Result<(), String> {
        Self::forget_at(&signature_path())
    }

    pub fn forget_at(path: &Path) -> Result<(), String> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("remove signature {}: {error}", path.display())),
        }
    }
}

fn signature_path() -> PathBuf {
    crate::persist::user_config_file("lector", "signature.toml")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_path(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lector-signature-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir.join("signature.toml")
    }

    fn pad_strokes() -> Vec<Vec<(f64, f64)>> {
        vec![
            vec![(140.0, 60.0), (280.0, 120.0), (420.0, 60.0)],
            // A tap: the dot of an "i".
            vec![(300.0, 40.0)],
        ]
    }

    #[test]
    fn pad_strokes_become_points_at_the_origin() {
        let signature = Signature::from_pad(&pad_strokes(), 560.0).unwrap();
        let unit = PAD_WIDTH_POINTS / 560.0;
        assert!((signature.width - 280.0 * unit).abs() < 1e-9);
        assert!((signature.height - 80.0 * unit).abs() < 1e-9);
        assert_eq!(signature.strokes.len(), 2, "the tap is kept as a stroke");
        let near = |got: (f64, f64), want: (f64, f64)| {
            (got.0 - want.0).abs() < 1e-9 && (got.1 - want.1).abs() < 1e-9
        };
        assert!(near(signature.strokes[0][0], (0.0, 20.0 * unit)));
        assert_eq!(signature.strokes[1].len(), 1);
        assert!(near(signature.strokes[1][0], (160.0 * unit, 0.0)));
    }

    #[test]
    fn nothing_drawn_is_not_a_signature() {
        assert!(Signature::from_pad(&[], 560.0).is_none());
        assert!(Signature::from_pad(&[vec![]], 560.0).is_none());
        assert!(Signature::from_pad(&[vec![(f64::NAN, 1.0)]], 560.0).is_none());
        assert!(Signature::from_pad(&pad_strokes(), 0.0).is_none());
    }

    #[test]
    fn placement_centres_scales_and_stays_on_the_page() {
        let signature = Signature::from_pad(&pad_strokes(), 560.0).unwrap();
        let placed = signature.placed((300.0, 400.0), 2.0);
        let xs = placed.iter().flatten().map(|p| p.0);
        let (left, right) = (
            xs.clone().fold(f64::INFINITY, f64::min),
            xs.fold(f64::NEG_INFINITY, f64::max),
        );
        assert!((left + right - 600.0).abs() < 1e-9, "centred on x = 300");
        assert!((right - left - signature.width * 2.0).abs() < 1e-9);

        let page = (612.0, 792.0);
        let half_width = signature.width / 2.0;
        assert_eq!(
            signature.center_on_page((300.0, 400.0), 1.0, page),
            (300.0, 400.0)
        );
        let corner = signature.center_on_page((0.0, 900.0), 1.0, page);
        assert!((corner.0 - half_width).abs() < 1e-9);
        assert!((corner.1 - (792.0 - signature.height / 2.0)).abs() < 1e-9);
        // Larger than the page: centred rather than pushed off one edge.
        assert_eq!(signature.center_on_page((10.0, 10.0), 100.0, page).0, 306.0);
    }

    #[test]
    fn saved_signature_round_trips_and_can_be_forgotten() {
        let path = test_path("round-trip");
        assert_eq!(Signature::load_from(&path).unwrap(), None);
        let signature = Signature::from_pad(&pad_strokes(), 560.0).unwrap();
        signature.save_to(&path).unwrap();
        assert_eq!(Signature::load_from(&path).unwrap(), Some(signature));
        Signature::forget_at(&path).unwrap();
        assert_eq!(Signature::load_from(&path).unwrap(), None);
        Signature::forget_at(&path).unwrap();
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn saved_signature_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let path = test_path("private");
        Signature::from_pad(&pad_strokes(), 560.0)
            .unwrap()
            .save_to(&path)
            .unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn damaged_signature_files_are_refused() {
        let path = test_path("damaged");
        fs::write(&path, "not = [toml").unwrap();
        assert!(Signature::load_from(&path).is_err());
        fs::write(&path, "width = 10.0\nheight = 5.0\nstrokes = []\n").unwrap();
        assert!(Signature::load_from(&path).is_err(), "no strokes");
        fs::write(
            &path,
            "width = 10.0\nheight = 5.0\nstrokes = [[[1.0, 1e9]]]\n",
        )
        .unwrap();
        assert!(Signature::load_from(&path).is_err(), "absurd coordinates");
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
