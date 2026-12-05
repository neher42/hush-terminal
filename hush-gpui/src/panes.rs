//! The terminals in one tab, as a tree of splits: side by side or top and bottom,
//! each part taking a share of its split. Dragging a divider moves the line
//! between two parts; dragging a terminal by its handle (see the workspace) moves
//! it next to another one.

use std::rc::Rc;

use gpui::{
    div, prelude::*, px, relative, rgb, AnyElement, App, Axis, Bounds, ElementId, Entity, Pixels,
    Point, Subscription, Window,
};

use crate::colors::Palette;
use crate::view::TerminalView;

/// No part of a split gets smaller than this while a divider is dragged.
const MIN_PART: f32 = 80.;

/// One terminal in the tree.
pub struct Terminal {
    pub view: Entity<TerminalView>,
    _events: Subscription,
}

impl Terminal {
    pub fn new(view: Entity<TerminalView>, events: Subscription) -> Self {
        Self {
            view,
            _events: events,
        }
    }
}

impl Leaf for Terminal {
    type Key = Entity<TerminalView>;

    fn key(&self) -> &Self::Key {
        &self.view
    }
}

pub type Pane = Layout<Terminal>;

/// What the tree holds, found by its key.
pub trait Leaf {
    type Key: PartialEq;
    fn key(&self) -> &Self::Key;
}

/// A side of a part, where another one can be put.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

impl Edge {
    fn axis(self) -> Axis {
        match self {
            Edge::Left | Edge::Right => Axis::Horizontal,
            Edge::Top | Edge::Bottom => Axis::Vertical,
        }
    }

    fn after(self) -> bool {
        matches!(self, Edge::Right | Edge::Bottom)
    }

    /// The side of `bounds` closest to `point`.
    pub fn nearest(bounds: Bounds<Pixels>, point: Point<Pixels>) -> Self {
        let x = f32::from(point.x - bounds.left()) / f32::from(bounds.size.width);
        let y = f32::from(point.y - bounds.top()) / f32::from(bounds.size.height);
        [
            (x, Edge::Left),
            (1. - x, Edge::Right),
            (y, Edge::Top),
            (1. - y, Edge::Bottom),
        ]
        .into_iter()
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map_or(Edge::Right, |(_, edge)| edge)
    }
}

pub enum Layout<T> {
    Leaf(T),
    /// The children's shares add up to 1. A split never holds a split of its own
    /// axis; those children are part of it directly.
    Split {
        axis: Axis,
        children: Vec<Part<T>>,
    },
}

pub struct Part<T> {
    pub layout: Layout<T>,
    pub share: f32,
}

impl<T: Leaf> Layout<T> {
    fn is(&self, key: &T::Key) -> bool {
        matches!(self, Layout::Leaf(leaf) if leaf.key() == key)
    }

    /// Every leaf, left to right and top to bottom.
    pub fn leaves(&self) -> Vec<&T> {
        let mut leaves = Vec::new();
        self.collect(&mut leaves);
        leaves
    }

    fn collect<'a>(&'a self, leaves: &mut Vec<&'a T>) {
        match self {
            Layout::Leaf(leaf) => leaves.push(leaf),
            Layout::Split { children, .. } => {
                children.iter().for_each(|part| part.layout.collect(leaves))
            }
        }
    }

    pub fn contains(&self, key: &T::Key) -> bool {
        match self {
            Layout::Leaf(leaf) => leaf.key() == key,
            Layout::Split { children, .. } => children.iter().any(|part| part.layout.contains(key)),
        }
    }

    /// Puts `new` at `edge` of `target`, sharing `target`'s space half and half.
    pub fn split(&mut self, target: &T::Key, edge: Edge, new: T) {
        self.insert(target, edge, &mut Some(new));
    }

    fn insert(&mut self, target: &T::Key, edge: Edge, new: &mut Option<T>) {
        match self {
            Layout::Leaf(leaf) => {
                if leaf.key() != target {
                    return;
                }
                let Some(new) = new.take() else {
                    return;
                };
                let old = std::mem::replace(
                    self,
                    Layout::Split {
                        axis: edge.axis(),
                        children: Vec::new(),
                    },
                );
                let (old, new) = (
                    Part {
                        layout: old,
                        share: 0.5,
                    },
                    Part {
                        layout: Layout::Leaf(new),
                        share: 0.5,
                    },
                );
                if let Layout::Split { children, .. } = self {
                    if edge.after() {
                        children.extend([old, new]);
                    } else {
                        children.extend([new, old]);
                    }
                }
            }
            Layout::Split { axis, children } => {
                if *axis == edge.axis() {
                    if let Some(i) = children.iter().position(|part| part.layout.is(target)) {
                        let Some(new) = new.take() else {
                            return;
                        };
                        let share = children[i].share / 2.;
                        children[i].share = share;
                        let at = if edge.after() { i + 1 } else { i };
                        children.insert(
                            at,
                            Part {
                                layout: Layout::Leaf(new),
                                share,
                            },
                        );
                        return;
                    }
                }
                for part in children {
                    part.layout.insert(target, edge, new);
                    if new.is_none() {
                        return;
                    }
                }
            }
        }
    }

    /// Takes `key` out, its space going to its neighbour. Returns false when it
    /// was the only leaf, which stays.
    pub fn remove(&mut self, key: &T::Key) -> bool {
        if self.is(key) {
            return false;
        }
        self.take(key);
        true
    }

    /// Moves `leaf` to `edge` of `target`. False when there is nothing to move.
    pub fn move_next_to(&mut self, leaf: &T::Key, target: &T::Key, edge: Edge) -> bool {
        if leaf == target || !self.contains(target) {
            return false;
        }
        let Some(taken) = self.take(leaf) else {
            return false;
        };
        self.split(target, edge, taken);
        true
    }

    /// Puts `new` along `edge` of everything: across the whole width or height.
    pub fn put_at_edge(&mut self, edge: Edge, new: T) {
        let mut part = Part {
            layout: Layout::Leaf(new),
            share: self.edge_share(edge),
        };
        match self {
            Layout::Split { axis, children } if *axis == edge.axis() => {
                for child in children.iter_mut() {
                    child.share *= 1. - part.share;
                }
                if edge.after() {
                    children.push(part);
                } else {
                    children.insert(0, part);
                }
            }
            _ => {
                let old = std::mem::replace(
                    self,
                    Layout::Split {
                        axis: edge.axis(),
                        children: Vec::new(),
                    },
                );
                let old = Part {
                    layout: old,
                    share: 1. - part.share,
                };
                if let Layout::Split { children, .. } = self {
                    part.share = 1. - old.share;
                    if edge.after() {
                        children.extend([old, part]);
                    } else {
                        children.extend([part, old]);
                    }
                }
            }
        }
    }

    /// The share of the whole a part put at `edge` of everything gets.
    pub fn edge_share(&self, edge: Edge) -> f32 {
        match self {
            Layout::Split { axis, children } if *axis == edge.axis() => {
                1. / (children.len() as f32 + 1.)
            }
            _ => 0.5,
        }
    }

    /// Moves `leaf` along `edge` of everything. False when it is the only leaf.
    pub fn move_to_edge(&mut self, leaf: &T::Key, edge: Edge) -> bool {
        let Some(taken) = self.take(leaf) else {
            return false;
        };
        self.put_at_edge(edge, taken);
        true
    }

    fn take(&mut self, key: &T::Key) -> Option<T> {
        let Layout::Split { axis, children } = self else {
            return None;
        };
        let taken = if let Some(i) = children.iter().position(|part| part.layout.is(key)) {
            let part = children.remove(i);
            let neighbour = i.saturating_sub(1).min(children.len().saturating_sub(1));
            if let Some(next) = children.get_mut(neighbour) {
                next.share += part.share;
            }
            match part.layout {
                Layout::Leaf(leaf) => Some(leaf),
                Layout::Split { .. } => None,
            }
        } else {
            let found = children
                .iter_mut()
                .enumerate()
                .find_map(|(i, part)| part.layout.take(key).map(|leaf| (i, leaf)));
            let (i, leaf) = found?;
            // A child left holding a split of this split's axis joins it.
            let joins =
                matches!(&children[i].layout, Layout::Split { axis: inner, .. } if inner == axis);
            if joins {
                let part = children.remove(i);
                if let Layout::Split {
                    children: grandchildren,
                    ..
                } = part.layout
                {
                    for (j, mut grandchild) in grandchildren.into_iter().enumerate() {
                        grandchild.share *= part.share;
                        children.insert(i + j, grandchild);
                    }
                }
            }
            Some(leaf)
        };
        if children.len() == 1 {
            let only = children.pop().expect("one child");
            *self = only.layout;
        }
        taken
    }

    /// Moves the divider before part `index` of the split at `path` to `at`, a
    /// share of the split's length from its start; neither part it divides gets
    /// smaller than `min`.
    pub fn set_divider(&mut self, path: &[usize], index: usize, at: f32, min: f32) {
        let mut node = self;
        for &i in path {
            let Layout::Split { children, .. } = node else {
                return;
            };
            let Some(part) = children.get_mut(i) else {
                return;
            };
            node = &mut part.layout;
        }
        let Layout::Split { children, .. } = node else {
            return;
        };
        if index == 0 || index >= children.len() {
            return;
        }
        let before: f32 = children[..index - 1].iter().map(|part| part.share).sum();
        let pair = children[index - 1].share + children[index].share;
        let min = min.min(pair / 2.);
        let first = (at - before).clamp(min, pair - min);
        children[index - 1].share = first;
        children[index].share = pair - first;
    }
}

/// A divider being dragged: the one before part `index` of the split at `path`.
pub struct DividerDrag {
    path: Vec<usize>,
    index: usize,
}

/// Nothing to show under the pointer while a divider is dragged.
struct NoPreview;

impl Render for NoPreview {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Called while a divider is dragged: its split's path, the divider's index, and
/// where it is and how small a part may get, both as shares of the split.
pub type Resize = Rc<dyn Fn(&[usize], usize, f32, f32, &mut Window, &mut App)>;

impl Pane {
    /// Every terminal, left to right and top to bottom.
    pub fn views(&self) -> Vec<Entity<TerminalView>> {
        self.leaves()
            .into_iter()
            .map(|leaf| leaf.view.clone())
            .collect()
    }

    /// `terminal` draws each terminal.
    pub fn render(
        &self,
        palette: &'static Palette,
        terminal: &mut dyn FnMut(&Entity<TerminalView>) -> AnyElement,
        resize: &Resize,
    ) -> AnyElement {
        self.render_at(&mut Vec::new(), palette, terminal, resize)
    }

    fn render_at(
        &self,
        path: &mut Vec<usize>,
        palette: &'static Palette,
        terminal: &mut dyn FnMut(&Entity<TerminalView>) -> AnyElement,
        resize: &Resize,
    ) -> AnyElement {
        let (axis, children) = match self {
            Layout::Leaf(leaf) => return terminal(&leaf.view),
            Layout::Split { axis, children } => (*axis, children),
        };
        let horizontal = axis == Axis::Horizontal;
        let here = path.clone();
        let on_resize = resize.clone();
        let mut split = div()
            .size_full()
            .flex()
            .when(!horizontal, |el| el.flex_col())
            .on_drag_move::<DividerDrag>(move |event, window, cx| {
                let drag = event.drag(cx);
                if drag.path != here {
                    return;
                }
                let bounds = event.bounds;
                let (pointer, start, length) = if horizontal {
                    (event.event.position.x, bounds.left(), bounds.size.width)
                } else {
                    (event.event.position.y, bounds.top(), bounds.size.height)
                };
                let length = f32::from(length);
                if length <= 0. {
                    return;
                }
                let (at, min) = (f32::from(pointer - start) / length, MIN_PART / length);
                let index = drag.index;
                on_resize(&drag.path.clone(), index, at, min, window, cx);
            });
        for (i, part) in children.iter().enumerate() {
            if i > 0 {
                split = split.child(divider(path.clone(), i, axis, palette));
            }
            path.push(i);
            let child = part.layout.render_at(path, palette, terminal, resize);
            path.pop();
            split = split.child(
                div()
                    .flex_basis(relative(part.share))
                    .flex_shrink()
                    .min_w_0()
                    .min_h_0()
                    .child(child),
            );
        }
        split.into_any_element()
    }
}

/// The line between two parts, with room either side of it to grab.
fn divider(path: Vec<usize>, index: usize, axis: Axis, palette: &Palette) -> impl IntoElement {
    let horizontal = axis == Axis::Horizontal;
    let id = ElementId::Name(format!("divider-{path:?}-{index}").into());
    let grip = div()
        .id(id)
        .absolute()
        .when(horizontal, |el| {
            el.top_0()
                .bottom_0()
                .left(px(-3.))
                .w(px(7.))
                .cursor_col_resize()
        })
        .when(!horizontal, |el| {
            el.left_0()
                .right_0()
                .top(px(-3.))
                .h(px(7.))
                .cursor_row_resize()
        })
        .occlude()
        .on_drag(DividerDrag { path, index }, |_, _, _, cx| {
            cx.new(|_| NoPreview)
        });
    div()
        .flex_none()
        .relative()
        .bg(rgb(palette.line))
        .when(horizontal, |el| el.w(px(1.)).h_full())
        .when(!horizontal, |el| el.h(px(1.)).w_full())
        .child(grip)
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Leaf for u32 {
        type Key = u32;
        fn key(&self) -> &u32 {
            self
        }
    }

    /// The tree as text: leaves, `h(...)` side by side, `v(...)` top and bottom,
    /// each part with its share in percent.
    fn show(layout: &Layout<u32>) -> String {
        match layout {
            Layout::Leaf(n) => n.to_string(),
            Layout::Split { axis, children } => {
                let parts: Vec<String> = children
                    .iter()
                    .map(|part| format!("{}:{}", show(&part.layout), (part.share * 100.).round()))
                    .collect();
                let name = if *axis == Axis::Horizontal { "h" } else { "v" };
                format!("{name}({})", parts.join(" "))
            }
        }
    }

    #[test]
    fn splitting_shares_the_space_of_the_split_part() {
        let mut layout = Layout::Leaf(1);
        layout.split(&1, Edge::Right, 2);
        assert_eq!(show(&layout), "h(1:50 2:50)");
        layout.split(&2, Edge::Right, 3);
        assert_eq!(show(&layout), "h(1:50 2:25 3:25)");
        layout.split(&1, Edge::Top, 4);
        assert_eq!(show(&layout), "h(v(4:50 1:50):50 2:25 3:25)");
    }

    #[test]
    fn removing_gives_the_space_to_the_neighbour() {
        let mut layout = Layout::Leaf(1);
        layout.split(&1, Edge::Right, 2);
        layout.split(&2, Edge::Right, 3);
        assert!(layout.remove(&2));
        assert_eq!(show(&layout), "h(1:75 3:25)");
        assert!(layout.remove(&1));
        assert_eq!(show(&layout), "3");
        assert!(!layout.remove(&3));
    }

    fn three_side_by_side() -> Layout<u32> {
        let mut layout = Layout::Leaf(1);
        layout.split(&1, Edge::Right, 2);
        layout.split(&2, Edge::Right, 3);
        layout
    }

    #[test]
    fn below_one_or_below_all() {
        let mut layout = three_side_by_side();
        assert!(layout.move_next_to(&3, &2, Edge::Bottom));
        assert_eq!(show(&layout), "h(1:50 v(2:50 3:50):50)");
        // Two on top and one across the bottom.
        let mut layout = three_side_by_side();
        assert!(layout.move_to_edge(&3, Edge::Bottom));
        assert_eq!(show(&layout), "v(h(1:50 2:50):50 3:50)");
    }

    #[test]
    fn along_an_edge_of_a_split_of_that_axis() {
        let mut layout = three_side_by_side();
        assert!(layout.move_to_edge(&3, Edge::Left));
        assert_eq!(show(&layout), "h(3:33 1:33 2:33)");
        let mut alone = Layout::Leaf(1);
        assert!(!alone.move_to_edge(&1, Edge::Left));
    }

    #[test]
    fn a_split_left_with_one_part_gives_way_to_it() {
        let mut layout = Layout::Leaf(1);
        layout.split(&1, Edge::Right, 2);
        layout.split(&2, Edge::Bottom, 3);
        assert_eq!(show(&layout), "h(1:50 v(2:50 3:50):50)");
        // 3 goes right of 1: the column under 2 is gone, and 2 and 3 join the row.
        assert!(layout.move_next_to(&3, &1, Edge::Right));
        assert_eq!(show(&layout), "h(1:25 3:25 2:50)");
    }

    #[test]
    fn moving_onto_itself_does_nothing() {
        let mut layout = Layout::Leaf(1);
        layout.split(&1, Edge::Right, 2);
        assert!(!layout.move_next_to(&1, &1, Edge::Left));
        assert!(!layout.move_next_to(&1, &9, Edge::Left));
        assert_eq!(show(&layout), "h(1:50 2:50)");
    }

    #[test]
    fn dividers_move_between_their_two_parts_only() {
        let mut layout = Layout::Leaf(1);
        layout.split(&1, Edge::Right, 2);
        layout.split(&2, Edge::Right, 3);
        // The divider between 2 and 3, moved to 60% of the way across.
        layout.set_divider(&[], 2, 0.6, 0.1);
        assert_eq!(show(&layout), "h(1:50 2:10 3:40)");
        // Not past the smallest size.
        layout.set_divider(&[], 2, 0.52, 0.1);
        assert_eq!(show(&layout), "h(1:50 2:10 3:40)");
        layout.set_divider(&[], 1, 0.2, 0.1);
        assert_eq!(show(&layout), "h(1:20 2:40 3:40)");
    }

    #[test]
    fn dividers_inside_nested_splits() {
        let mut layout = Layout::Leaf(1);
        layout.split(&1, Edge::Right, 2);
        layout.split(&2, Edge::Bottom, 3);
        layout.set_divider(&[1], 1, 0.7, 0.1);
        assert_eq!(show(&layout), "h(1:50 v(2:70 3:30):50)");
    }

    #[test]
    fn nearest_edge() {
        let bounds = Bounds::new(gpui::point(px(0.), px(0.)), gpui::size(px(200.), px(100.)));
        let at = |x: f32, y: f32| Edge::nearest(bounds, gpui::point(px(x), px(y)));
        assert_eq!(at(10., 50.), Edge::Left);
        assert_eq!(at(190., 50.), Edge::Right);
        assert_eq!(at(100., 10.), Edge::Top);
        assert_eq!(at(100., 95.), Edge::Bottom);
    }
}
