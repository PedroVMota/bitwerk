//! Where things are: components and wire segments in buckets of 16 × 16
//! grid units, so that "what is here?" does not look at the whole circuit.

use std::collections::{BTreeSet, HashMap};

use bw_core::{Applied, Circuit, ComponentId, GridPos, SegmentId};

const BUCKET: i32 = 16;
/// Segments over more buckets than this are kept in a list of their own.
const MAX_BUCKETS: i64 = 64;

/// A rectangle of grid points, both corners included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Area {
    pub lo: GridPos,
    pub hi: GridPos,
}

impl Area {
    /// The rectangle with these two corners.
    pub(crate) fn of(a: GridPos, b: GridPos) -> Self {
        Self { lo: GridPos::new(a.x.min(b.x), a.y.min(b.y)), hi: GridPos::new(a.x.max(b.x), a.y.max(b.y)) }
    }

    pub(crate) fn grown(self, by: i32) -> Self {
        Self { lo: self.lo.offset(-by, -by), hi: self.hi.offset(by, by) }
    }

    pub(crate) fn touches(&self, o: &Self) -> bool {
        self.lo.x <= o.hi.x && o.lo.x <= self.hi.x && self.lo.y <= o.hi.y && o.lo.y <= self.hi.y
    }

    /// Do the inner parts overlap (more than a shared edge)?
    pub(crate) fn overlaps(&self, o: &Self) -> bool {
        self.lo.x < o.hi.x && o.lo.x < self.hi.x && self.lo.y < o.hi.y && o.lo.y < self.hi.y
    }

    pub(crate) fn has(&self, p: GridPos) -> bool {
        p.x >= self.lo.x && p.x <= self.hi.x && p.y >= self.lo.y && p.y <= self.hi.y
    }

    /// Width and height in grid units.
    pub(crate) fn size(&self) -> (i64, i64) {
        (i64::from(self.hi.x) - i64::from(self.lo.x), i64::from(self.hi.y) - i64::from(self.lo.y))
    }

    fn buckets(&self) -> (std::ops::RangeInclusive<i32>, std::ops::RangeInclusive<i32>) {
        let b = |v: i32| v.div_euclid(BUCKET);
        (b(self.lo.x)..=b(self.hi.x), b(self.lo.y)..=b(self.hi.y))
    }

    fn bucket_count(&self) -> i64 {
        let (xs, ys) = self.buckets();
        let n = |r: &std::ops::RangeInclusive<i32>| i64::from(*r.end()) - i64::from(*r.start()) + 1;
        n(&xs).saturating_mul(n(&ys))
    }
}

/// The body of a component as an area.
pub(crate) fn body(c: &bw_core::Component) -> Area {
    let b = c.bounds();
    Area { lo: b.min, hi: b.max }
}

#[derive(Debug, Default)]
struct Bucket {
    components: Vec<ComponentId>,
    segments: Vec<SegmentId>,
}

/// The index. Building it costs one pass over the circuit; an update only
/// what an edit touched.
#[derive(Debug, Default)]
pub(crate) struct Space {
    buckets: HashMap<(i32, i32), Bucket>,
    components: HashMap<ComponentId, Area>,
    /// By segment id.
    segments: Vec<Option<(GridPos, GridPos)>>,
    long: BTreeSet<SegmentId>,
}

impl Space {
    pub(crate) fn new(c: &Circuit) -> Self {
        let mut s = Self::default();
        s.components.reserve(c.component_count());
        s.segments.resize(c.segment_id_bound(), None);
        for comp in c.components() {
            s.put_component(c, comp.id);
        }
        for (id, _) in c.segments() {
            s.put_segment(c, id);
        }
        s
    }

    /// Follows an edit already applied to `c`.
    pub(crate) fn update(&mut self, c: &Circuit, applied: &Applied) {
        for &id in &applied.components {
            self.put_component(c, id);
        }
        for &id in &applied.segments {
            self.put_segment(c, id);
        }
    }

    fn put_component(&mut self, c: &Circuit, id: ComponentId) {
        let new = c.component(id).map(body);
        let old = self.components.get(&id).copied();
        if old == new {
            return;
        }
        if let Some(a) = old {
            let (xs, ys) = a.buckets();
            for key in xs.flat_map(|x| ys.clone().map(move |y| (x, y))) {
                if let Some(b) = self.buckets.get_mut(&key) {
                    b.components.retain(|&o| o != id);
                }
            }
            self.components.remove(&id);
        }
        if let Some(a) = new {
            let (xs, ys) = a.buckets();
            for key in xs.flat_map(|x| ys.clone().map(move |y| (x, y))) {
                self.buckets.entry(key).or_default().components.push(id);
            }
            self.components.insert(id, a);
        }
    }

    fn put_segment(&mut self, c: &Circuit, id: SegmentId) {
        let i = id.0 as usize;
        if self.segments.len() <= i {
            self.segments.resize(i + 1, None);
        }
        let new = c.segment_ends(id);
        let Some(slot) = self.segments.get_mut(i) else { return };
        let old = std::mem::replace(slot, new);
        if old == new {
            return;
        }
        if let Some((a, b)) = old {
            let area = Area::of(a, b);
            if area.bucket_count() > MAX_BUCKETS {
                self.long.remove(&id);
            } else {
                let (xs, ys) = area.buckets();
                for key in xs.flat_map(|x| ys.clone().map(move |y| (x, y))) {
                    if let Some(b) = self.buckets.get_mut(&key) {
                        b.segments.retain(|&o| o != id);
                    }
                }
            }
        }
        if let Some((a, b)) = new {
            let area = Area::of(a, b);
            if area.bucket_count() > MAX_BUCKETS {
                self.long.insert(id);
            } else {
                let (xs, ys) = area.buckets();
                for key in xs.flat_map(|x| ys.clone().map(move |y| (x, y))) {
                    self.buckets.entry(key).or_default().segments.push(id);
                }
            }
        }
    }

    /// Visits the buckets of an area: at most the ones that exist.
    fn each_bucket(&self, area: &Area, mut f: impl FnMut(&Bucket)) {
        let (xs, ys) = area.buckets();
        if area.bucket_count() > i64::try_from(self.buckets.len()).unwrap_or(i64::MAX) {
            for (&(x, y), b) in &self.buckets {
                if xs.contains(&x) && ys.contains(&y) {
                    f(b);
                }
            }
        } else {
            for key in xs.flat_map(|x| ys.clone().map(move |y| (x, y))) {
                if let Some(b) = self.buckets.get(&key) {
                    f(b);
                }
            }
        }
    }

    /// Components whose body touches the area, in id order.
    pub(crate) fn components_in(&self, area: &Area) -> Vec<(ComponentId, Area)> {
        let mut ids: Vec<ComponentId> = Vec::new();
        self.each_bucket(area, |b| ids.extend_from_slice(&b.components));
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter()
            .filter_map(|id| Some((id, *self.components.get(&id)?)))
            .filter(|(_, a)| a.touches(area))
            .collect()
    }

    /// Segments that touch the area, in id order, with their ends.
    pub(crate) fn segments_in(&self, area: &Area) -> Vec<(SegmentId, GridPos, GridPos)> {
        let mut ids: Vec<SegmentId> = self.long.iter().copied().collect();
        self.each_bucket(area, |b| ids.extend_from_slice(&b.segments));
        ids.sort_unstable();
        ids.dedup();
        ids.into_iter()
            .filter_map(|id| {
                let (a, b) = (*self.segments.get(id.0 as usize)?)?;
                Area::of(a, b).touches(area).then_some((id, a, b))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bw_core::{Edit, stress};

    /// The index answers like a search through the whole circuit, also
    /// after edits.
    #[test]
    fn same_answers_as_a_full_search() {
        let mut c = stress::generate(600).unwrap();
        let mut s = Space::new(&c);
        let areas = [
            Area::of(GridPos::new(-5, -5), GridPos::new(30, 12)),
            Area::of(GridPos::new(100, 3), GridPos::new(100, 3)),
            Area::of(GridPos::new(-9000, -9000), GridPos::new(9000, 9000)),
            Area::of(GridPos::new(50, 0), GridPos::new(2000, 1)),
        ];
        for step in 0..40u32 {
            let id = ComponentId(step * 7);
            let edit = match step % 3 {
                0 => Edit::MoveComponent(id, GridPos::new(i32::try_from(step).unwrap() * 40, 5)),
                1 => Edit::RemoveComponent(id),
                _ => Edit::MoveComponent(id, GridPos::new(-3000, -20)),
            };
            let applied = c.apply(&edit).unwrap();
            s.update(&c, &applied);
        }
        for a in areas {
            let comps: Vec<ComponentId> = c.components().filter(|k| body(k).touches(&a)).map(|k| k.id).collect();
            assert_eq!(s.components_in(&a).into_iter().map(|x| x.0).collect::<Vec<_>>(), comps);
            let segs: Vec<SegmentId> = c
                .segments()
                .map(|(id, _)| id)
                .filter(|&id| c.segment_ends(id).is_some_and(|(p, q)| Area::of(p, q).touches(&a)))
                .collect();
            assert_eq!(s.segments_in(&a).into_iter().map(|x| x.0).collect::<Vec<_>>(), segs);
        }
    }
}
