//! Squarified treemap: lays a folder out as rectangles and paints them into one image.

use std::sync::Arc;

use blood_tree_engine::kind::Kind;
use blood_tree_engine::report::Report;
use blood_tree_engine::scan::NodeId;
use rune::{Color, Pixels, oklch};
use serde::{Deserialize, Serialize};
use streemap::Rect;

use crate::theme;

/// Items smaller than this many square pixels merge into their folder's background.
const MIN_TILE_AREA: f64 = 5.0;
const MIN_FOLDER_SIDE: f64 = 6.0;
const FOLDER_INSET: f64 = 2.0;
pub const TITLE_HEIGHT: f32 = 16.0;
const TITLED_MIN_WIDTH: f64 = 70.0;
const TITLED_MIN_HEIGHT: f64 = 48.0;

/// One drawn rectangle, in points from the map's top-left corner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tile {
    pub id: NodeId,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Tile {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ColorBy {
    Type,
    Age,
}

/// Which files stay bright while the rest of the map dims.
#[derive(Clone, PartialEq, Debug)]
pub enum Highlight {
    Extension(String),
    /// Sorted ids. A folder keeps everything inside it bright.
    Items(Arc<Vec<NodeId>>),
}

#[derive(Clone, PartialEq, Debug)]
pub struct MapRequest {
    pub root: NodeId,
    pub width: f32,
    pub height: f32,
    /// Physical pixels per point.
    pub scale: f32,
    pub dark: bool,
    pub color_by: ColorBy,
    /// Free bytes to show beside the files, or zero.
    pub free: u64,
    pub highlight: Option<Highlight>,
    /// Seconds since 1970, for colouring by age.
    pub now: u32,
}

/// A title strip. Folders that only hold one other folder share the strip of the innermost one.
#[derive(Clone, Copy, Debug)]
pub struct Titled {
    pub tile: Tile,
    pub outermost: NodeId,
    /// 1 for the folders directly inside the map.
    pub depth: u32,
}

#[derive(Default)]
pub struct Treemap {
    pub pixels: Pixels,
    /// Width and height in points.
    pub size: (f32, f32),
    /// Left, top, width and height of the part that stands for free space, and its bytes.
    pub free: Option<([f32; 4], u64)>,
    /// Files, and folders too small to subdivide.
    pub tiles: Vec<Tile>,
    /// Subdivided folders, outermost first.
    pub folders: Vec<Tile>,
    /// The folders that have room for a title strip.
    pub titled: Vec<Titled>,
}

struct Layout<'a> {
    report: &'a Report,
    scale: f64,
    map: Treemap,
}

type Slot = (Option<NodeId>, f64, Rect<f64>);

impl Treemap {
    pub fn new(report: &Report, request: &MapRequest) -> Treemap {
        let scale = request.scale;
        let (w, h) = ((request.width * scale).floor() as usize, (request.height * scale).floor() as usize);
        if w == 0 || h == 0 {
            return Treemap::default();
        }
        let mut layout = Layout { report, scale: scale as f64, map: Treemap::default() };
        let (whole, used) = (Rect::from_size(w as f64, h as f64), report.tree.counted(request.root) as f64);
        let share = used / (used + request.free as f64).max(1.0);
        // Along the shorter side, so that it stays apart from the files and is not a sliver.
        let (files, free) = if w >= h {
            let files = Rect { w: (whole.w * share).round(), ..whole };
            (files, Rect { x: files.w, w: whole.w - files.w, ..whole })
        } else {
            let files = Rect { h: (whole.h * share).round(), ..whole };
            (files, Rect { y: files.h, h: whole.h - files.h, ..whole })
        };
        layout.folder(request.root, files, 0);
        let points = [free.x, free.y, free.w, free.h].map(|v| (v / f64::from(scale)) as f32);
        layout.map.free = (request.free > 0).then_some((points, request.free));
        layout.map.size = (w as f32 / scale, h as f32 / scale);
        let mut map = layout.map;
        map.pixels = Pixels::from_rgba(w as u32, h as u32, paint(report, &map, request, w, h));
        map
    }

    /// The smallest item drawn at a point.
    pub fn at(&self, x: f32, y: f32) -> Option<NodeId> {
        let hit = |t: &&Tile| t.contains(x, y);
        self.tiles.iter().find(hit).or_else(|| self.folders.iter().rev().find(hit)).map(|t| t.id)
    }

    /// The same picture for a tree in which items have other ids or are gone.
    pub fn renumbered(&self, now: impl Fn(NodeId) -> Option<NodeId>) -> Treemap {
        let tiles = |tiles: &[Tile]| tiles.iter().filter_map(|t| Some(Tile { id: now(t.id)?, ..*t })).collect();
        let titled = |t: &Titled| Some(Titled { tile: Tile { id: now(t.tile.id)?, ..t.tile }, outermost: now(t.outermost)?, ..*t });
        Treemap {
            pixels: self.pixels.clone(),
            size: self.size,
            free: self.free,
            tiles: tiles(&self.tiles),
            folders: tiles(&self.folders),
            titled: self.titled.iter().filter_map(titled).collect(),
        }
    }

    pub fn tile(&self, id: NodeId) -> Option<Tile> {
        self.tiles.iter().chain(&self.folders).find(|t| t.id == id).copied()
    }
}

impl Layout<'_> {
    fn tile(&self, id: NodeId, r: Rect<f64>) -> Tile {
        let points = |v: f64| (v / self.scale) as f32;
        Tile { id, x: points(r.x), y: points(r.y), w: points(r.w), h: points(r.h) }
    }

    fn only_folder(&self, id: NodeId) -> Option<NodeId> {
        match self.report.children_by_size(id) {
            [only] if self.report.tree.is_dir(*only) => Some(*only),
            _ => None,
        }
    }

    fn folder(&mut self, outermost: NodeId, outer: Rect<f64>, depth: u32) {
        let mut id = outermost;
        self.map.folders.push(self.tile(id, outer));
        while let Some(only) = self.only_folder(id).filter(|_| depth > 0) {
            id = only;
            self.map.folders.push(self.tile(id, outer));
        }

        let has_title = depth > 0
            && outer.w >= TITLED_MIN_WIDTH * self.scale
            && outer.h >= TITLED_MIN_HEIGHT * self.scale;
        let inset = match depth {
            0 => 0.0,
            _ if has_title => FOLDER_INSET * self.scale,
            _ => 1.0,
        };
        let mut inner = Rect { x: outer.x + inset, y: outer.y + inset, w: outer.w - 2.0 * inset, h: outer.h - 2.0 * inset };
        if has_title {
            self.map.titled.push(Titled { tile: self.tile(id, outer), outermost, depth });
            let title = f64::from(TITLE_HEIGHT) * self.scale - inset;
            inner.y += title;
            inner.h -= title;
        }

        for (child, _, rect) in self.slots(id, inner) {
            let Some(child) = child else { continue };
            let subdivides = self.report.tree.is_dir(child) && rect.w >= MIN_FOLDER_SIDE && rect.h >= MIN_FOLDER_SIDE;
            if subdivides {
                self.folder(child, rect, depth + 1);
            } else {
                let tile = self.tile(child, rect);
                self.map.tiles.push(tile);
            }
        }
    }

    /// Splits `inner` between the visible children, plus one unnamed slot for all the tiny ones.
    fn slots(&self, id: NodeId, inner: Rect<f64>) -> Vec<Slot> {
        let empty = Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
        let children = self.report.children_by_size(id);
        let size = |&c: &NodeId| self.report.tree.counted(c) as f64;
        let total: f64 = children.iter().map(size).sum();
        if total <= 0.0 || inner.w <= 0.0 || inner.h <= 0.0 {
            return Vec::new();
        }
        let smallest = total * MIN_TILE_AREA / (inner.w * inner.h);
        let visible = children.partition_point(|c| size(c) >= smallest);
        let mut slots: Vec<Slot> = children[..visible].iter().map(|c| (Some(*c), size(c), empty)).collect();
        let rest: f64 = children[visible..].iter().map(size).sum();
        if rest > 0.0 {
            let at = slots.partition_point(|s| s.1 >= rest);
            slots.insert(at, (None, rest, empty));
        }
        streemap::squarify(inner, &mut slots, |s| s.1, |s, rect| s.2 = rect);
        slots
    }
}

type Rgb = [f32; 3];

fn srgb(c: Color) -> Rgb {
    [c.r, c.g, c.b].map(rune::color::srgb_encode)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

struct Highlighter<'a> {
    report: &'a Report,
    highlight: Option<&'a Highlight>,
}

impl Highlighter<'_> {
    fn is_bright(&self, id: NodeId) -> bool {
        let tree = &self.report.tree;
        match self.highlight {
            None => true,
            Some(Highlight::Extension(wanted)) => {
                let extension = tree.name(id).rsplit_once('.').map_or("", |(_, e)| e);
                !tree.is_dir(id) && extension.eq_ignore_ascii_case(wanted)
            }
            Some(Highlight::Items(ids)) => {
                std::iter::successors(Some(id), |&at| tree.parent(at)).any(|at| ids.binary_search(&at).is_ok())
            }
        }
    }
}

/// What a folder too small to divide mostly holds: the largest file in the largest folder, all the way down.
fn main_file(report: &Report, id: NodeId) -> NodeId {
    let largest = |&at: &NodeId| report.tree.is_dir(at).then(|| report.children_by_size(at).first().copied()).flatten();
    std::iter::successors(Some(id), largest).last().unwrap_or(id)
}

fn paint(report: &Report, map: &Treemap, request: &MapRequest, width: usize, height: usize) -> Vec<u8> {
    let scale = request.scale;
    let mut rgba = vec![0u8; width * height * 4];
    let bounds = |t: &Tile| {
        let edge = |v: f32, max: usize| ((v * scale).round() as usize).min(max);
        (edge(t.x, width), edge(t.y, height), edge(t.x + t.w, width), edge(t.y + t.h, height))
    };
    let (seam, folder_fill) = if request.dark {
        (srgb(oklch(0.17, 0.0, 0.0)), srgb(oklch(0.30, 0.0, 0.0)))
    } else {
        (srgb(oklch(0.99, 0.0, 0.0)), srgb(oklch(0.90, 0.0, 0.0)))
    };

    for (i, folder) in map.folders.iter().enumerate() {
        let (x0, y0, x1, y1) = bounds(folder);
        fill(&mut rgba, width, (x0, y0, x1, y1), quantize(seam));
        if i > 0 {
            fill(&mut rgba, width, (x0, y0, x1.saturating_sub(1), y1.saturating_sub(1)), quantize(folder_fill));
        }
    }

    let highlighter = Highlighter { report, highlight: request.highlight.as_ref() };
    for tile in &map.tiles {
        let (x0, y0, x1, y1) = bounds(tile);
        let shown = main_file(report, tile.id);
        let node = report.tree.info(shown);
        let color = match request.color_by {
            _ if report.tree.is_dir(shown) => theme::kind(Kind::Other),
            ColorBy::Type => theme::kind(Kind::of(report.tree.name(shown))),
            ColorBy::Age if node.modified == 0 => theme::kind(Kind::Other),
            ColorBy::Age => theme::age(request.now.saturating_sub(node.modified) as f32 / 86_400.0),
        };
        let mut base = srgb(color);
        if !highlighter.is_bright(tile.id) {
            base = mix(base, folder_fill, 0.82);
        }
        // A seam between tiles, only where they are big enough to spare a pixel.
        let gap = usize::from(x1 - x0 > 3 && y1 - y0 > 3);
        let (right, bottom) = (x1.saturating_sub(gap), y1.saturating_sub(gap));
        if gap == 1 {
            // Half strength, or areas full of small tiles turn into a grid of lines.
            fill(&mut rgba, width, (x0, y0, x1, y1), quantize(mix(base, seam, 0.5)));
        }
        fill(&mut rgba, width, (x0, y0, right, bottom), quantize(base));
    }
    rgba
}

fn quantize(c: Rgb) -> [u8; 4] {
    let [r, g, b] = c.map(|v| (v * 255.0).clamp(0.0, 255.0) as u8);
    [r, g, b, 255]
}

fn fill(rgba: &mut [u8], width: usize, (x0, y0, x1, y1): (usize, usize, usize, usize), color: [u8; 4]) {
    if x0 >= x1 {
        return;
    }
    for y in y0..y1 {
        let row = &mut rgba[(y * width + x0) * 4..(y * width + x1) * 4];
        row.as_chunks_mut::<4>().0.fill(color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blood_tree_engine::scan::ROOT;
    use std::fs;

    #[test]
    fn tile_areas_match_file_sizes() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        fs::write(dir.path().join("big.bin"), vec![1u8; 3 << 20]).unwrap();
        fs::write(dir.path().join("sub").join("small.bin"), vec![1u8; 1 << 20]).unwrap();
        let report = Report::scan(dir.path(), |_| true).unwrap();
        let request = MapRequest {
            root: ROOT, width: 400.0, height: 400.0, scale: 1.0, dark: true, color_by: ColorBy::Type, free: 0, highlight: None, now: 0,
        };
        let map = Treemap::new(&report, &request);

        let named = |name: &str| report.tree.ids().find(|&id| report.tree.name(id) == name).unwrap();
        let area = |name: &str| map.tile(named(name)).map(|t| t.w * t.h).unwrap();
        assert!((area("big.bin") / 160_000.0 - 0.75).abs() < 0.01);
        assert!((area("sub") / 160_000.0 - 0.25).abs() < 0.01);

        let small = map.tile(named("small.bin")).unwrap();
        assert_eq!(map.at(small.x + small.w / 2.0, small.y + small.h / 2.0), Some(small.id));
    }
}
