use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::persist::{open_lock_file, write_private_atomic};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocumentRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

pub fn document_point_to_display(
    x: f64,
    y: f64,
    page_width: f64,
    page_height: f64,
    rotation: i32,
) -> (f64, f64) {
    match rotation.rem_euclid(360) {
        90 => (page_height - y, x),
        180 => (page_width - x, page_height - y),
        270 => (y, page_width - x),
        _ => (x, y),
    }
}

pub fn document_rect_to_display(
    rect: DocumentRect,
    page_width: f64,
    page_height: f64,
    rotation: i32,
) -> DocumentRect {
    match rotation.rem_euclid(360) {
        90 => DocumentRect {
            x: page_height - rect.y - rect.height,
            y: rect.x,
            width: rect.height,
            height: rect.width,
        },
        180 => DocumentRect {
            x: page_width - rect.x - rect.width,
            y: page_height - rect.y - rect.height,
            width: rect.width,
            height: rect.height,
        },
        270 => DocumentRect {
            x: rect.y,
            y: page_width - rect.x - rect.width,
            width: rect.height,
            height: rect.width,
        },
        _ => rect,
    }
}

pub fn display_rect_to_document(
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    page_width: f64,
    page_height: f64,
    rotation: i32,
) -> Option<DocumentRect> {
    if ![x1, y1, x2, y2, page_width, page_height]
        .into_iter()
        .all(f64::is_finite)
        || page_width <= 0.0
        || page_height <= 0.0
    {
        return None;
    }
    let (display_width, display_height) = match rotation.rem_euclid(360) {
        90 | 270 => (page_height, page_width),
        _ => (page_width, page_height),
    };
    let left = x1.min(x2).clamp(0.0, display_width);
    let right = x1.max(x2).clamp(0.0, display_width);
    let top = y1.min(y2).clamp(0.0, display_height);
    let bottom = y1.max(y2).clamp(0.0, display_height);
    if right - left <= 0.5 || bottom - top <= 0.5 {
        return None;
    }
    let to_document = |x: f64, y: f64| match rotation.rem_euclid(360) {
        90 => (y, page_height - x),
        180 => (page_width - x, page_height - y),
        270 => (page_width - y, x),
        _ => (x, y),
    };
    let points = [
        to_document(left, top),
        to_document(right, top),
        to_document(left, bottom),
        to_document(right, bottom),
    ];
    let min_x = points
        .iter()
        .map(|point| point.0)
        .fold(f64::INFINITY, f64::min);
    let max_x = points
        .iter()
        .map(|point| point.0)
        .fold(f64::NEG_INFINITY, f64::max);
    let min_y = points
        .iter()
        .map(|point| point.1)
        .fold(f64::INFINITY, f64::min);
    let max_y = points
        .iter()
        .map(|point| point.1)
        .fold(f64::NEG_INFINITY, f64::max);
    Some(DocumentRect {
        x: min_x,
        y: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "kind")]
pub enum AnnotationKind {
    Highlight,
    Note { text: String },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Annotation {
    pub id: String,
    pub page: i32,
    pub rect: DocumentRect,
    /// Extra fragments after `rect`. Empty means the mark is a single rectangle
    /// (legacy files, notes). A multi-line highlight is one annotation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rects: Vec<DocumentRect>,
    #[serde(flatten)]
    pub kind: AnnotationKind,
}

impl Annotation {
    pub fn fragments(&self) -> impl Iterator<Item = DocumentRect> + '_ {
        std::iter::once(self.rect).chain(self.rects.iter().copied())
    }
}

pub fn union_rects(rects: &[DocumentRect]) -> Option<DocumentRect> {
    let first = *rects.first()?;
    let mut min_x = first.x;
    let mut min_y = first.y;
    let mut max_x = first.x + first.width;
    let mut max_y = first.y + first.height;
    for rect in rects.iter().skip(1) {
        min_x = min_x.min(rect.x);
        min_y = min_y.min(rect.y);
        max_x = max_x.max(rect.x + rect.width);
        max_y = max_y.max(rect.y + rect.height);
    }
    Some(DocumentRect {
        x: min_x,
        y: min_y,
        width: max_x - min_x,
        height: max_y - min_y,
    })
}

fn rect_is_valid(rect: DocumentRect) -> bool {
    rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct AnnotationStore {
    #[serde(default)]
    documents: HashMap<String, Vec<Annotation>>,
    #[serde(skip)]
    added: HashMap<String, Vec<Annotation>>,
    #[serde(skip)]
    deleted: HashMap<String, HashSet<String>>,
}

static NEXT_ANNOTATION_ID: AtomicUsize = AtomicUsize::new(0);

pub fn new_annotation(page: i32, rect: DocumentRect, kind: AnnotationKind) -> Annotation {
    new_annotation_from_rects(page, vec![rect], kind)
        .expect("a single finite rectangle is a valid annotation")
}

pub fn new_annotation_from_rects(
    page: i32,
    rects: Vec<DocumentRect>,
    kind: AnnotationKind,
) -> Option<Annotation> {
    let mut rects = rects
        .into_iter()
        .filter(|rect| rect_is_valid(*rect))
        .collect::<Vec<_>>();
    if rects.is_empty() {
        return None;
    }
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let sequence = NEXT_ANNOTATION_ID.fetch_add(1, Ordering::Relaxed);
    let rect = rects.remove(0);
    Some(Annotation {
        id: format!("{}-{timestamp}-{sequence}", std::process::id()),
        page,
        rect,
        rects,
        kind,
    })
}

impl AnnotationStore {
    pub fn load(document: &Path) -> Result<Self, String> {
        Self::load_with_legacy(&annotation_path(), document)
    }

    pub(crate) fn load_with_legacy(legacy: &Path, document: &Path) -> Result<Self, String> {
        Self::load_from_path(&document_store_path(legacy, document)?)
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => return Err(format!("read annotation store {}: {error}", path.display())),
        };
        let store: Self = toml::from_str(&text)
            .map_err(|error| format!("parse annotation store {}: {error}", path.display()))?;
        store.validate()?;
        Ok(store)
    }

    pub fn save(&mut self, document: &Path) -> Result<(), String> {
        self.save_with_legacy(&annotation_path(), document)
    }

    pub(crate) fn save_with_legacy(
        &mut self,
        legacy: &Path,
        document: &Path,
    ) -> Result<(), String> {
        self.save_to(&document_store_path(legacy, document)?)
    }

    pub fn save_to(&mut self, path: &Path) -> Result<(), String> {
        let dir = path
            .parent()
            .ok_or_else(|| format!("annotation path {} has no parent", path.display()))?;
        fs::create_dir_all(dir)
            .map_err(|error| format!("create annotation directory {}: {error}", dir.display()))?;
        let lock_path = path.with_extension("toml.lock");
        let lock = open_lock_file(&lock_path)?;
        lock.lock()
            .map_err(|error| format!("lock annotation store {}: {error}", lock_path.display()))?;

        // Reload only after acquiring the lock. A parse error aborts before
        // replacement, so corrupt user data remains available for recovery.
        let mut merged = Self::load_from_path(path)?;
        merged.merge_changes(self);
        merged.validate()?;
        let text = toml::to_string_pretty(&merged)
            .map_err(|error| format!("serialize annotation store {}: {error}", path.display()))?;
        write_private_atomic(path, text.as_bytes())?;
        *self = merged;
        Ok(())
    }

    pub fn add(&mut self, path: &Path, annotation: Annotation) {
        let key = path.to_string_lossy().into_owned();
        let id = annotation.id.clone();
        let annotations = self.documents.entry(key.clone()).or_default();
        annotations.retain(|existing| existing.id != id);
        annotations.push(annotation.clone());
        let added = self.added.entry(key.clone()).or_default();
        added.retain(|existing| existing.id != id);
        added.push(annotation);
        if let Some(deleted) = self.deleted.get_mut(&key) {
            deleted.remove(&id);
        }
    }

    pub fn remove(&mut self, path: &Path, id: &str) -> bool {
        let key = path.to_string_lossy().into_owned();
        let Some(annotations) = self.documents.get_mut(&key) else {
            return false;
        };
        let before = annotations.len();
        annotations.retain(|annotation| annotation.id != id);
        if annotations.len() == before {
            return false;
        }
        self.deleted
            .entry(key.clone())
            .or_default()
            .insert(id.into());
        if let Some(added) = self.added.get_mut(&key) {
            added.retain(|annotation| annotation.id != id);
        }
        true
    }

    pub fn for_document(&self, path: &Path) -> &[Annotation] {
        self.documents
            .get(path.to_string_lossy().as_ref())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn merge_changes(&mut self, changes: &Self) {
        for (document, ids) in &changes.deleted {
            if let Some(annotations) = self.documents.get_mut(document) {
                annotations.retain(|annotation| !ids.contains(&annotation.id));
            }
        }
        for (document, additions) in &changes.added {
            let annotations = self.documents.entry(document.clone()).or_default();
            for addition in additions {
                annotations.retain(|existing| existing.id != addition.id);
                annotations.push(addition.clone());
            }
        }
        self.documents
            .retain(|_, annotations| !annotations.is_empty());
        self.added.clear();
        self.deleted.clear();
    }

    fn validate(&self) -> Result<(), String> {
        let mut ids = HashSet::new();
        for (document, annotations) in &self.documents {
            if document.is_empty() {
                return Err("annotation store contains an empty document path".into());
            }
            for annotation in annotations {
                if annotation.id.is_empty()
                    || annotation.page < 0
                    || !annotation.fragments().all(rect_is_valid)
                {
                    return Err(format!("invalid annotation in {document}"));
                }
                if !ids.insert((document, &annotation.id)) {
                    return Err(format!(
                        "duplicate annotation id {} in {document}",
                        annotation.id
                    ));
                }
                if matches!(&annotation.kind, AnnotationKind::Note { text } if text.trim().is_empty())
                {
                    return Err(format!("empty annotation note in {document}"));
                }
            }
        }
        Ok(())
    }
}

fn annotation_path() -> PathBuf {
    crate::persist::user_config_file("lector", "annotations.toml")
}

fn document_filename(document: &Path) -> String {
    let digest = glib::compute_checksum_for_data(
        glib::ChecksumType::Sha256,
        document.to_string_lossy().as_bytes(),
    )
    .expect("GLib supports SHA-256");
    format!("{digest}.toml")
}

/// Split the original library once. Every reader goes through this gate, and
/// a failed import can resume under the same lock without replacing a shard.
fn document_store_path(legacy: &Path, document: &Path) -> Result<PathBuf, String> {
    let dir = legacy.with_extension("");
    let marker = dir.join(".imported");
    let exists = |path: &Path| {
        path.try_exists()
            .map_err(|e| format!("inspect {}: {e}", path.display()))
    };
    if !exists(&marker)? && exists(legacy)? {
        let lock = open_lock_file(&legacy.with_extension("toml.lock"))?;
        lock.lock()
            .map_err(|e| format!("lock {} for import: {e}", legacy.display()))?;
        if !exists(&marker)? {
            let library = AnnotationStore::load_from_path(legacy)?;
            fs::create_dir_all(&dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
            for (key, annotations) in library.documents {
                if annotations.is_empty() {
                    continue;
                }
                let file = dir.join(document_filename(Path::new(&key)));
                if !exists(&file)? {
                    let store = AnnotationStore {
                        documents: HashMap::from([(key, annotations)]),
                        ..Default::default()
                    };
                    let text = toml::to_string_pretty(&store).map_err(|e| e.to_string())?;
                    write_private_atomic(&file, text.as_bytes())?;
                }
            }
            write_private_atomic(&marker, b"1\n")?;
        }
    }
    Ok(dir.join(document_filename(document)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static NEXT_TEST_DIR: AtomicUsize = AtomicUsize::new(0);

    fn test_path(name: &str) -> PathBuf {
        let id = NEXT_TEST_DIR.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "lector-annotations-{name}-{}-{id}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create test annotation directory");
        dir.join("annotations.toml")
    }

    fn highlight(id: &str, page: i32) -> Annotation {
        Annotation {
            id: id.into(),
            page,
            rect: DocumentRect {
                x: 10.0,
                y: 20.0,
                width: 30.0,
                height: 12.0,
            },
            rects: Vec::new(),
            kind: AnnotationKind::Highlight,
        }
    }

    #[test]
    fn stale_writers_merge_annotations_for_the_same_document() {
        let store_path = test_path("merge");
        let document = Path::new("/documents/shared.pdf");
        let mut first = AnnotationStore::load_from_path(&store_path).unwrap();
        let mut second = AnnotationStore::load_from_path(&store_path).unwrap();
        first.add(document, highlight("first", 1));
        second.add(document, highlight("second", 2));

        first.save_to(&store_path).unwrap();
        second.save_to(&store_path).unwrap();

        let merged = AnnotationStore::load_from_path(&store_path).unwrap();
        let ids = merged
            .for_document(document)
            .iter()
            .map(|annotation| annotation.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, vec!["first", "second"]);
        fs::remove_dir_all(store_path.parent().unwrap()).unwrap();
    }

    #[test]
    fn note_text_and_region_round_trip() {
        let store_path = test_path("note-round-trip");
        let document = Path::new("/documents/notes.pdf");
        let note = Annotation {
            id: "note-1".into(),
            page: 4,
            rect: DocumentRect {
                x: 11.0,
                y: 22.0,
                width: 33.0,
                height: 44.0,
            },
            rects: Vec::new(),
            kind: AnnotationKind::Note {
                text: "Revisit this assumption.".into(),
            },
        };
        let mut store = AnnotationStore::default();
        store.add(document, note.clone());
        store.save_to(&store_path).unwrap();
        assert_eq!(
            AnnotationStore::load_from_path(&store_path)
                .unwrap()
                .for_document(document),
            &[note]
        );
        fs::remove_dir_all(store_path.parent().unwrap()).unwrap();
    }

    #[test]
    fn annotation_bounds_round_trip_at_every_rotation() {
        let original = DocumentRect {
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
        };
        let expected = [
            (
                0,
                DocumentRect {
                    x: 10.0,
                    y: 20.0,
                    width: 30.0,
                    height: 40.0,
                },
            ),
            (
                90,
                DocumentRect {
                    x: 140.0,
                    y: 10.0,
                    width: 40.0,
                    height: 30.0,
                },
            ),
            (
                180,
                DocumentRect {
                    x: 60.0,
                    y: 140.0,
                    width: 30.0,
                    height: 40.0,
                },
            ),
            (
                270,
                DocumentRect {
                    x: 20.0,
                    y: 60.0,
                    width: 40.0,
                    height: 30.0,
                },
            ),
        ];
        for (rotation, displayed) in expected {
            assert_eq!(
                document_rect_to_display(original, 100.0, 200.0, rotation),
                displayed,
                "display bounds at {rotation}°"
            );
            assert_eq!(
                display_rect_to_document(
                    displayed.x,
                    displayed.y,
                    displayed.x + displayed.width,
                    displayed.y + displayed.height,
                    100.0,
                    200.0,
                    rotation,
                ),
                Some(original),
                "round trip at {rotation}°"
            );
        }
    }

    #[test]
    fn corrupt_annotation_store_is_reported_and_never_replaced() {
        let store_path = test_path("corrupt");
        let corrupt = "this is not = valid [toml";
        fs::write(&store_path, corrupt).unwrap();
        assert!(AnnotationStore::load_from_path(&store_path).is_err());

        let mut fresh = AnnotationStore::default();
        fresh.add(Path::new("/documents/a.pdf"), highlight("new", 0));
        assert!(fresh.save_to(&store_path).is_err());
        assert_eq!(fs::read_to_string(&store_path).unwrap(), corrupt);
        fs::remove_dir_all(store_path.parent().unwrap()).unwrap();
    }

    #[test]
    fn stale_deletion_does_not_discard_another_writers_addition() {
        let store_path = test_path("delete-merge");
        let document = Path::new("/documents/shared.pdf");
        let mut initial = AnnotationStore::default();
        initial.add(document, highlight("old", 0));
        initial.save_to(&store_path).unwrap();
        let mut deleting = AnnotationStore::load_from_path(&store_path).unwrap();
        let mut adding = AnnotationStore::load_from_path(&store_path).unwrap();
        assert!(deleting.remove(document, "old"));
        adding.add(document, highlight("new", 1));
        adding.save_to(&store_path).unwrap();
        deleting.save_to(&store_path).unwrap();

        let merged = AnnotationStore::load_from_path(&store_path).unwrap();
        assert_eq!(merged.for_document(document), &[highlight("new", 1)]);
        fs::remove_dir_all(store_path.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn saved_annotation_store_and_lock_are_private() {
        use std::os::unix::fs::PermissionsExt;

        let store_path = test_path("permissions");
        let mut store = AnnotationStore::default();
        store.add(Path::new("/documents/a.pdf"), highlight("private", 0));
        store.save_to(&store_path).unwrap();
        for path in [&store_path, &store_path.with_extension("toml.lock")] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        fs::remove_dir_all(store_path.parent().unwrap()).unwrap();
    }

    #[test]
    fn multi_fragment_highlight_is_one_annotation() {
        let store_path = test_path("multi-rect");
        let document = Path::new("/documents/paper.pdf");
        let first = DocumentRect {
            x: 10.0,
            y: 20.0,
            width: 80.0,
            height: 12.0,
        };
        let second = DocumentRect {
            x: 10.0,
            y: 36.0,
            width: 40.0,
            height: 12.0,
        };
        let annotation =
            new_annotation_from_rects(2, vec![first, second], AnnotationKind::Highlight).unwrap();
        assert_eq!(annotation.rect, first);
        assert_eq!(annotation.rects, vec![second]);
        assert_eq!(
            annotation.fragments().collect::<Vec<_>>(),
            vec![first, second]
        );
        assert_eq!(
            union_rects(&annotation.fragments().collect::<Vec<_>>()),
            Some(DocumentRect {
                x: 10.0,
                y: 20.0,
                width: 80.0,
                height: 28.0,
            })
        );

        let mut store = AnnotationStore::default();
        store.add(document, annotation.clone());
        store.save_to(&store_path).unwrap();
        let loaded = AnnotationStore::load_from_path(&store_path)
            .unwrap()
            .for_document(document)
            .to_vec();
        assert_eq!(loaded, vec![annotation.clone()]);

        let text = fs::read_to_string(&store_path).unwrap();
        assert!(text.contains("rects"), "extra fragments must persist");

        let mut deleting = AnnotationStore::load_from_path(&store_path).unwrap();
        assert!(deleting.remove(document, &annotation.id));
        deleting.save_to(&store_path).unwrap();
        assert!(AnnotationStore::load_from_path(&store_path)
            .unwrap()
            .for_document(document)
            .is_empty());
        fs::remove_dir_all(store_path.parent().unwrap()).unwrap();
    }

    #[test]
    fn legacy_single_rect_files_still_load() {
        let store_path = test_path("legacy-rect");
        let document = Path::new("/documents/old.pdf");
        let mut store = AnnotationStore::default();
        store.add(
            document,
            new_annotation(1, highlight("legacy", 1).rect, AnnotationKind::Highlight),
        );
        store.save_to(&store_path).unwrap();
        let text = fs::read_to_string(&store_path).unwrap();
        assert!(
            !text.contains("rects"),
            "a single fragment must not write extra rects: {text}"
        );
        let loaded = AnnotationStore::load_from_path(&store_path).unwrap();
        let marks = loaded.for_document(document);
        assert_eq!(marks.len(), 1);
        assert!(marks[0].rects.is_empty());
        assert_eq!(marks[0].fragments().count(), 1);
        fs::remove_dir_all(store_path.parent().unwrap()).unwrap();
    }

    #[test]
    fn legacy_library_splits_into_per_document_files_and_keeps_original() {
        let legacy = test_path("legacy-import");
        let first_doc = Path::new("/documents/first.pdf");
        let second_doc = Path::new("/documents/second.pdf");
        let mut old_store = AnnotationStore::default();
        old_store.add(first_doc, highlight("first-mark", 0));
        old_store.add(second_doc, highlight("second-mark", 3));
        old_store.save_to(&legacy).unwrap();
        let legacy_before = fs::read_to_string(&legacy).unwrap();

        let mut loaded_first = AnnotationStore::load_with_legacy(&legacy, first_doc).unwrap();
        assert_eq!(
            loaded_first.for_document(first_doc),
            &[highlight("first-mark", 0)]
        );
        assert!(loaded_first.for_document(second_doc).is_empty());
        assert_eq!(fs::read_to_string(&legacy).unwrap(), legacy_before);

        let shard_dir = legacy.with_extension("");
        let second_shard = shard_dir.join(document_filename(second_doc));
        let second_before = fs::read_to_string(&second_shard).unwrap();
        loaded_first.add(first_doc, highlight("first-added", 1));
        loaded_first.save_with_legacy(&legacy, first_doc).unwrap();

        assert_eq!(fs::read_to_string(&second_shard).unwrap(), second_before);
        let loaded_second = AnnotationStore::load_with_legacy(&legacy, second_doc).unwrap();
        assert_eq!(
            loaded_second.for_document(second_doc),
            &[highlight("second-mark", 3)]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for path in [
                shard_dir.join(document_filename(first_doc)),
                second_shard,
                shard_dir.join(".imported"),
                legacy.with_extension("toml.lock"),
            ] {
                assert_eq!(
                    fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                    0o600,
                    "{} must be private",
                    path.display()
                );
            }
        }
        fs::remove_dir_all(legacy.parent().unwrap()).unwrap();
    }

    #[test]
    fn interrupted_import_resumes_without_replacing_existing_shards() {
        let legacy = test_path("interrupted-import");
        let first_doc = Path::new("/documents/first.pdf");
        let second_doc = Path::new("/documents/second.pdf");
        let mut old_store = AnnotationStore::default();
        old_store.add(first_doc, highlight("legacy-first", 0));
        old_store.add(second_doc, highlight("legacy-second", 2));
        old_store.save_to(&legacy).unwrap();

        let shard_dir = legacy.with_extension("");
        fs::create_dir_all(&shard_dir).unwrap();
        let first_shard = shard_dir.join(document_filename(first_doc));
        let mut existing = AnnotationStore::default();
        existing.add(first_doc, highlight("kept-first", 4));
        existing.save_to(&first_shard).unwrap();
        assert!(!shard_dir.join(".imported").exists());

        let loaded_second = AnnotationStore::load_with_legacy(&legacy, second_doc).unwrap();
        assert_eq!(
            loaded_second.for_document(second_doc),
            &[highlight("legacy-second", 2)]
        );
        assert!(shard_dir.join(".imported").exists());

        let loaded_first = AnnotationStore::load_with_legacy(&legacy, first_doc).unwrap();
        assert_eq!(
            loaded_first.for_document(first_doc),
            &[highlight("kept-first", 4)]
        );
        fs::remove_dir_all(legacy.parent().unwrap()).unwrap();
    }

    #[test]
    fn concurrent_writers_import_and_edit_per_document_stores_safely() {
        let legacy = test_path("concurrent-import");
        let shared_doc = PathBuf::from("/documents/shared.pdf");
        let other_doc = PathBuf::from("/documents/other.pdf");
        let mut old_store = AnnotationStore::default();
        old_store.add(&shared_doc, highlight("from-legacy", 0));
        old_store.add(&other_doc, highlight("other-legacy", 1));
        old_store.save_to(&legacy).unwrap();

        let workers = (0..4)
            .map(|i| {
                let legacy = legacy.clone();
                let doc = if i < 3 {
                    shared_doc.clone()
                } else {
                    other_doc.clone()
                };
                std::thread::spawn(move || {
                    let mut store = AnnotationStore::load_with_legacy(&legacy, &doc).unwrap();
                    store.add(&doc, highlight(&format!("worker-{i}"), i));
                    store.save_with_legacy(&legacy, &doc).unwrap();
                })
            })
            .collect::<Vec<_>>();
        for worker in workers {
            worker.join().unwrap();
        }

        let shared = AnnotationStore::load_with_legacy(&legacy, &shared_doc).unwrap();
        let mut shared_ids = shared
            .for_document(&shared_doc)
            .iter()
            .map(|mark| mark.id.as_str())
            .collect::<Vec<_>>();
        shared_ids.sort();
        assert_eq!(
            shared_ids,
            vec!["from-legacy", "worker-0", "worker-1", "worker-2"]
        );

        let other = AnnotationStore::load_with_legacy(&legacy, &other_doc).unwrap();
        let mut other_ids = other
            .for_document(&other_doc)
            .iter()
            .map(|mark| mark.id.as_str())
            .collect::<Vec<_>>();
        other_ids.sort();
        assert_eq!(other_ids, vec!["other-legacy", "worker-3"]);
        fs::remove_dir_all(legacy.parent().unwrap()).unwrap();
    }

    #[test]
    fn corrupt_legacy_library_blocks_import_and_stays_untouched() {
        let legacy = test_path("corrupt-legacy");
        let doc = Path::new("/documents/a.pdf");
        let corrupt = "broken = [toml";
        fs::write(&legacy, corrupt).unwrap();

        assert!(AnnotationStore::load_with_legacy(&legacy, doc).is_err());
        let mut fresh = AnnotationStore::default();
        fresh.add(doc, highlight("new", 0));
        assert!(fresh.save_with_legacy(&legacy, doc).is_err());
        assert!(!legacy.with_extension("").join(".imported").exists());
        assert_eq!(fs::read_to_string(&legacy).unwrap(), corrupt);
        fs::remove_dir_all(legacy.parent().unwrap()).unwrap();
    }
}
