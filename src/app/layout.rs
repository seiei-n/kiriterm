//! Split-pane binary layout tree, tabs, and panes.

use std::collections::HashMap;

use gpui::Entity;

use crate::session::{SavedLayout, SavedSplitDir};
use crate::term::TerminalSession;
use super::profile::Profile;

/// State of an in-progress divider drag.
#[derive(Clone, Copy)]
pub(super) struct DividerDrag {
    pub(super) tab: usize,
    pub(super) split_id: usize,
    pub(super) dir: SplitDir,
    pub(super) start: f32,
    pub(super) start_ratio: f32,
    pub(super) span: f32,
}

/// Direction of a split.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SplitDir {
    /// Panes side by side with a vertical divider (Cmd+D).
    Row,
    /// Panes stacked with a horizontal divider (Cmd+Shift+D).
    Column,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FocusDir {
    Left,
    Right,
    Up,
    Down,
}

/// Binary split tree. Leaves reference pane ids.
#[derive(Clone)]
pub(super) enum LayoutNode {
    Leaf(usize),
    Split {
        id: usize,
        dir: SplitDir,
        ratio: f32,
        first: Box<LayoutNode>,
        second: Box<LayoutNode>,
    },
}

impl LayoutNode {
    /// Replace the leaf `target` with a split containing `target` and `new_id`.
    pub(super) fn split_leaf(
        &mut self,
        target: usize,
        new_id: usize,
        dir: SplitDir,
        split_id: usize,
    ) -> bool {
        match self {
            LayoutNode::Leaf(id) if *id == target => {
                *self = LayoutNode::Split {
                    id: split_id,
                    dir,
                    ratio: 0.5,
                    first: Box::new(LayoutNode::Leaf(target)),
                    second: Box::new(LayoutNode::Leaf(new_id)),
                };
                true
            }
            LayoutNode::Leaf(_) => false,
            LayoutNode::Split { first, second, .. } => {
                first.split_leaf(target, new_id, dir, split_id)
                    || second.split_leaf(target, new_id, dir, split_id)
            }
        }
    }

    pub(super) fn split_ratio(&self, id: usize) -> Option<f32> {
        match self {
            LayoutNode::Leaf(_) => None,
            LayoutNode::Split { id: sid, ratio, first, second, .. } => {
                if *sid == id {
                    Some(*ratio)
                } else {
                    first.split_ratio(id).or_else(|| second.split_ratio(id))
                }
            }
        }
    }

    pub(super) fn set_split_ratio(&mut self, id: usize, new_ratio: f32) -> bool {
        match self {
            LayoutNode::Leaf(_) => false,
            LayoutNode::Split { id: sid, ratio, first, second, .. } => {
                if *sid == id {
                    *ratio = new_ratio;
                    true
                } else {
                    first.set_split_ratio(id, new_ratio) || second.set_split_ratio(id, new_ratio)
                }
            }
        }
    }

    /// Leaf ids under the first and second child of the split `id`.
    pub(super) fn split_leaves(&self, id: usize) -> Option<(Vec<usize>, Vec<usize>)> {
        match self {
            LayoutNode::Leaf(_) => None,
            LayoutNode::Split { id: sid, first, second, .. } => {
                if *sid == id {
                    let mut a = Vec::new();
                    let mut b = Vec::new();
                    first.leaf_ids(&mut a);
                    second.leaf_ids(&mut b);
                    Some((a, b))
                } else {
                    first.split_leaves(id).or_else(|| second.split_leaves(id))
                }
            }
        }
    }

    /// First split in the tree: (id, direction, ratio). Used by tests.
    #[cfg(test)]
    pub(super) fn first_split(&self) -> Option<(usize, SplitDir, f32)> {
        match self {
            LayoutNode::Leaf(_) => None,
            LayoutNode::Split { id, dir, ratio, first, second } => first
                .first_split()
                .or_else(|| second.first_split())
                .or(Some((*id, *dir, *ratio))),
        }
    }

    /// Remove a leaf. Returns true if this node became empty and must be
    /// removed from its parent.
    pub(super) fn remove_leaf(&mut self, target: usize) -> bool {
        match self {
            LayoutNode::Leaf(id) => *id == target,
            LayoutNode::Split { first, second, .. } => {
                let first_empty = first.remove_leaf(target);
                let second_empty = second.remove_leaf(target);
                match (first_empty, second_empty) {
                    (false, false) => false,
                    (true, false) => {
                        let other = std::mem::replace(second.as_mut(), LayoutNode::Leaf(0));
                        *self = other;
                        false
                    }
                    (false, true) => {
                        let other = std::mem::replace(first.as_mut(), LayoutNode::Leaf(0));
                        *self = other;
                        false
                    }
                    (true, true) => true,
                }
            }
        }
    }

    pub(super) fn leaf_ids(&self, out: &mut Vec<usize>) {
        match self {
            LayoutNode::Leaf(id) => out.push(*id),
            LayoutNode::Split { first, second, .. } => {
                first.leaf_ids(out);
                second.leaf_ids(out);
            }
        }
    }

    /// Normalized rectangles (x, y, w, h in 0..1) for each pane.
    pub(super) fn collect_rects(
        &self,
        rect: (f32, f32, f32, f32),
        out: &mut Vec<(usize, (f32, f32, f32, f32))>,
    ) {
        match self {
            LayoutNode::Leaf(id) => out.push((*id, rect)),
            LayoutNode::Split { dir, ratio, first, second, .. } => {
                let (x, y, w, h) = rect;
                match dir {
                    SplitDir::Row => {
                        let w1 = w * ratio;
                        first.collect_rects((x, y, w1, h), out);
                        second.collect_rects((x + w1, y, w - w1, h), out);
                    }
                    SplitDir::Column => {
                        let h1 = h * ratio;
                        first.collect_rects((x, y, w, h1), out);
                        second.collect_rects((x, y + h1, w, h - h1), out);
                    }
                }
            }
        }
    }

    pub(super) fn to_saved(&self) -> SavedLayout {
        match self {
            LayoutNode::Leaf(id) => SavedLayout::Leaf { id: *id },
            LayoutNode::Split {
                dir,
                ratio,
                first,
                second,
                ..
            } => SavedLayout::Split {
                dir: match dir {
                    SplitDir::Row => SavedSplitDir::Row,
                    SplitDir::Column => SavedSplitDir::Column,
                },
                ratio: *ratio,
                first: Box::new(first.to_saved()),
                second: Box::new(second.to_saved()),
            },
        }
    }

    pub(super) fn from_saved(
        saved: &SavedLayout,
        id_map: &HashMap<usize, usize>,
        next_split: &mut usize,
    ) -> Option<Self> {
        match saved {
            SavedLayout::Leaf { id } => Some(LayoutNode::Leaf(*id_map.get(id)?)),
            SavedLayout::Split {
                dir,
                ratio,
                first,
                second,
            } => {
                let first = Self::from_saved(first, id_map, next_split);
                let second = Self::from_saved(second, id_map, next_split);
                match (first, second) {
                    (Some(f), Some(s)) => {
                        let id = *next_split;
                        *next_split += 1;
                        Some(LayoutNode::Split {
                            id,
                            dir: match dir {
                                SavedSplitDir::Row => SplitDir::Row,
                                SavedSplitDir::Column => SplitDir::Column,
                            },
                            ratio: ratio.clamp(0.08, 0.92),
                            first: Box::new(f),
                            second: Box::new(s),
                        })
                    }
                    (Some(only), None) | (None, Some(only)) => Some(only),
                    (None, None) => None,
                }
            }
        }
    }
}

pub(super) struct Pane {
    pub(super) id: usize,
    pub(super) session: Entity<TerminalSession>,
    pub(super) profile: Profile,
}

pub(super) struct Tab {
    pub(super) root: LayoutNode,
    pub(super) panes: Vec<Pane>,
    pub(super) active_pane: usize,
    /// Present when this tab mirrors a tmux window in control mode.
    pub(super) tmux_window_id: Option<u32>,
    /// When true, `active_pane` temporarily fills the entire tab viewport.
    pub(super) zoomed: bool,
}

impl Tab {
    pub(super) fn single(id: usize, session: Entity<TerminalSession>, profile: Profile) -> Self {
        Self {
            root: LayoutNode::Leaf(id),
            panes: vec![Pane { id, session, profile }],
            active_pane: id,
            tmux_window_id: None,
            zoomed: false,
        }
    }

    pub(super) fn is_tmux(&self) -> bool {
        self.tmux_window_id.is_some()
    }

    pub(super) fn session(&self, id: usize) -> Option<Entity<TerminalSession>> {
        self.panes.iter().find(|p| p.id == id).map(|p| p.session.clone())
    }

    pub(super) fn active_session(&self) -> Entity<TerminalSession> {
        self.session(self.active_pane)
            .or_else(|| self.panes.first().map(|p| p.session.clone()))
            .expect("tab has at least one pane")
    }

    pub(super) fn active_profile(&self) -> &Profile {
        self.panes
            .iter()
            .find(|p| p.id == self.active_pane)
            .or_else(|| self.panes.first())
            .map(|p| &p.profile)
            .expect("tab has at least one pane")
    }

    pub(super) fn profile_of(&self, id: usize) -> Option<Profile> {
        self.panes.iter().find(|p| p.id == id).map(|p| p.profile.clone())
    }

    pub(super) fn leaf_ids(&self) -> Vec<usize> {
        let mut out = Vec::new();
        self.root.leaf_ids(&mut out);
        out
    }
}
