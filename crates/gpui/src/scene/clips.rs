use super::ClipId;
use crate::{Bounds, Corners, Pixels, Point, ScaledPixels, TransformationMatrix};
use gpui_util::{canonical_float_bits, collections::FxHashMap};

/// The clips [`Clips::sweep`] leaves alone, however few of them are in use.
const MIN_SWEPT_CLIPS: usize = 256;

const CUTS_TO_BOUNDS: u32 = 1;
const FADES: u32 = 2;

/// What cuts the content of a [`ContentMask`](crate::ContentMask) besides its bounds, and where the
/// content's coordinates are in the window. A mask names one by its [`ClipId`].
///
/// All lengths are in device pixels. A clip cuts to a rectangle, whose corners may be round, or
/// fades along a line, both in its own coordinates, or only places its content in the window.
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(C)]
pub struct Clip {
    /// Maps the coordinates of the clip, and of the content under it, to the window's.
    transformation: TransformationMatrix,
    /// Maps the window's coordinates to the clip's.
    inverse: TransformationMatrix,
    bounds: Bounds<ScaledPixels>,
    corner_radii: Corners<ScaledPixels>,
    fade_from: Point<ScaledPixels>,
    fade_to: Point<ScaledPixels>,
    outer: ClipId,
    cuts: u32,
    // A whole number of 16-byte texels, for renderers that read clips from a texture.
    pad: [u32; 2],
}

impl Clip {
    /// A clip that cuts nothing and places its content in the window with `transformation`, or
    /// `None` if that flattens it to a line or a point.
    pub fn new(transformation: TransformationMatrix) -> Option<Self> {
        Some(Self {
            transformation,
            inverse: transformation.inverse()?,
            bounds: Bounds::default(),
            corner_radii: Corners::default(),
            fade_from: Point::default(),
            fade_to: Point::default(),
            outer: ClipId::NONE,
            cuts: 0,
            pad: [0; 2],
        })
    }

    /// Cuts to `bounds`, with corners of `corner_radii`.
    pub fn to_bounds(
        self,
        bounds: Bounds<ScaledPixels>,
        corner_radii: Corners<ScaledPixels>,
    ) -> Self {
        Self {
            bounds,
            corner_radii,
            cuts: self.cuts | CUTS_TO_BOUNDS,
            ..self
        }
    }

    /// Fades along the line through `from`, up to which content is whole, and `to`, from which on
    /// it is gone.
    pub fn fading(self, from: Point<ScaledPixels>, to: Point<ScaledPixels>) -> Self {
        Self {
            fade_from: from,
            fade_to: to,
            cuts: self.cuts | FADES,
            ..self
        }
    }

    /// Cuts to what `outer` leaves too.
    pub fn inside(self, outer: ClipId) -> Self {
        Self { outer, ..self }
    }

    fn cuts_to_bounds(&self) -> bool {
        self.cuts & CUTS_TO_BOUNDS != 0
    }

    fn key(&self) -> ClipKey {
        let Self {
            transformation,
            inverse: _,
            bounds,
            corner_radii,
            fade_from,
            fade_to,
            outer,
            cuts,
            pad: _,
        } = self;
        let [[xx, xy], [yx, yy]] = transformation.rotation_scale;
        let [x, y] = transformation.translation;
        let floats = [
            xx,
            xy,
            yx,
            yy,
            x,
            y,
            bounds.origin.x.0,
            bounds.origin.y.0,
            bounds.size.width.0,
            bounds.size.height.0,
            corner_radii.top_left.0,
            corner_radii.top_right.0,
            corner_radii.bottom_right.0,
            corner_radii.bottom_left.0,
            fade_from.x.0,
            fade_from.y.0,
            fade_to.x.0,
            fade_to.y.0,
        ];
        (floats.map(canonical_float_bits), *outer, *cuts)
    }
}

type ClipKey = ([u32; 18], ClipId, u32);

/// The clips named by content masks, each kept once.
///
/// A clip keeps its [`ClipId`] from frame to frame for as long as it is in use, so primitives and
/// hitboxes recorded in one frame can be replayed in another, and masks can be compared by it.
pub(crate) struct Clips {
    /// Indexed by [`ClipId`]. The first is what [`ClipId::NONE`] names, and cuts nothing.
    entries: Vec<Clip>,
    ids: FxHashMap<ClipKey, ClipId>,
    unused: Vec<ClipId>,
    sweep_at: usize,
}

impl Default for Clips {
    fn default() -> Self {
        let none = Clip::new(TransformationMatrix::unit()).expect("the unit matrix has an inverse");
        Self {
            entries: vec![none],
            ids: FxHashMap::default(),
            unused: Vec::new(),
            sweep_at: MIN_SWEPT_CLIPS,
        }
    }
}

impl Clips {
    pub(crate) fn as_slice(&self) -> &[Clip] {
        &self.entries
    }

    pub(crate) fn insert(&mut self, clip: Clip) -> ClipId {
        let changes_nothing =
            clip.cuts == 0 && clip.transformation == self.transformation(clip.outer);
        if changes_nothing {
            return clip.outer;
        }
        let key = clip.key();
        if let Some(id) = self.ids.get(&key) {
            return *id;
        }
        let id = if let Some(id) = self.unused.pop() {
            self.entries[id.0 as usize] = clip;
            id
        } else {
            let id = ClipId(self.entries.len() as u32);
            self.entries.push(clip);
            id
        };
        self.ids.insert(key, id);
        id
    }

    fn get(&self, id: ClipId) -> &Clip {
        &self.entries[id.0 as usize]
    }

    /// What maps the coordinates under `id` to the window's.
    pub(crate) fn transformation(&self, id: ClipId) -> TransformationMatrix {
        self.get(id).transformation
    }

    /// What maps the window's coordinates to those under `id`.
    pub(crate) fn inverse(&self, id: ClipId) -> TransformationMatrix {
        self.get(id).inverse
    }

    /// `id`, or if it only places its content in the window, the clip it is inside.
    pub(crate) fn nearest_cut(&self, id: ClipId) -> ClipId {
        let clip = self.get(id);
        if clip.cuts == 0 { clip.outer } else { id }
    }

    /// `id` and the clips it is inside, innermost first.
    fn chain(&self, id: ClipId) -> impl Iterator<Item = &Clip> {
        let clip = |id: ClipId| (id != ClipId::NONE).then(|| self.get(id));
        std::iter::successors(clip(id), move |inner| clip(inner.outer))
    }

    /// Whether `position`, in the window, is inside the rectangles of `id` and of the clips it is
    /// inside. Round corners and fades don't change where content is hit.
    pub(crate) fn contains(&self, id: ClipId, position: Point<ScaledPixels>) -> bool {
        let position = position.map(|value| Pixels(value.0));
        self.chain(id).all(|clip| {
            let position = clip.inverse.apply(position);
            !clip.cuts_to_bounds()
                || clip
                    .bounds
                    .contains(&position.map(|value| ScaledPixels(value.0)))
        })
    }

    /// The bounds in the window of what is left of `bounds`, which are under `id`.
    pub(crate) fn window_bounds(
        &self,
        id: ClipId,
        bounds: Bounds<ScaledPixels>,
    ) -> Bounds<ScaledPixels> {
        if id == ClipId::NONE || bounds.is_empty() {
            return bounds;
        }
        let bounds = self.transformation(id).transform_bounds(bounds);
        self.chain(id)
            .filter(|clip| clip.cuts_to_bounds())
            .fold(bounds, |bounds, clip| {
                bounds.intersect(&clip.transformation.transform_bounds(clip.bounds))
            })
    }

    pub(crate) fn wants_sweep(&self) -> bool {
        self.entries.len() - self.unused.len() > self.sweep_at
    }

    /// Lets go of every clip that isn't one of `used`, nor around one.
    pub(crate) fn sweep(&mut self, used: impl IntoIterator<Item = ClipId>) {
        let mut is_used = vec![false; self.entries.len()];
        is_used[0] = true;
        for mut id in used {
            while !std::mem::replace(&mut is_used[id.0 as usize], true) {
                id = self.get(id).outer;
            }
        }
        self.ids.retain(|_, id| is_used[id.0 as usize]);
        self.unused.clear();
        self.unused.extend(
            (0..self.entries.len())
                .rev()
                .filter(|index| !is_used[*index])
                .map(|index| ClipId(index as u32)),
        );
        self.sweep_at = (2 * self.ids.len()).max(MIN_SWEPT_CLIPS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{point, size};

    fn moved(by: f32) -> Clip {
        let by = point(ScaledPixels(by), ScaledPixels(0.));
        Clip::new(TransformationMatrix::unit().translate(by)).expect("a move has an inverse")
    }

    #[test]
    fn a_clip_keeps_its_id_until_it_is_no_longer_used() {
        let mut clips = Clips::default();
        let outer = clips.insert(moved(1.));
        let inner = clips.insert(moved(2.).inside(outer));
        let other = clips.insert(moved(3.));
        assert_eq!(clips.insert(moved(1.)), outer);
        assert_ne!(clips.insert(moved(2.)), inner);

        clips.sweep([inner]);
        assert_eq!(clips.insert(moved(2.).inside(outer)), inner);
        assert_eq!(clips.insert(moved(1.)), outer);
        let entries = clips.entries.len();
        clips.insert(moved(4.));
        clips.insert(moved(5.));
        assert_eq!(
            clips.entries.len(),
            entries,
            "unused places are taken again"
        );
        assert_ne!(clips.transformation(other), moved(3.).transformation);
    }

    #[test]
    fn a_position_is_inside_a_clip_and_those_around_it() {
        let mut clips = Clips::default();
        let square = |side| {
            Bounds::new(
                Point::default(),
                size(ScaledPixels(side), ScaledPixels(side)),
            )
        };
        let outer = clips.insert(moved(10.).to_bounds(square(10.), Corners::default()));
        let inner = clips.insert(
            moved(5.)
                .to_bounds(square(10.), Corners::default())
                .inside(outer),
        );
        let inside = |x| clips.contains(inner, point(ScaledPixels(x), ScaledPixels(5.)));
        assert_eq!([7., 12., 17.].map(inside), [false, true, false]);
        assert_eq!(
            clips.window_bounds(inner, square(100.)),
            Bounds::from_corners(
                point(ScaledPixels(10.), ScaledPixels(0.)),
                point(ScaledPixels(15.), ScaledPixels(10.)),
            )
        );
    }
}
