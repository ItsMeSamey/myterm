//! Toolkit-independent MyTerm window topology and interaction policy.
//! QWidget and QSplitter are a projection, never the authority for pane order.
use std::os::raw::c_int;

// Test-only receipt: count actual active-owner lookups, not elapsed time.
#[cfg(test)]
thread_local! {
    static ACTIVE_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}



const HORIZONTAL: u32 = 1;
const VERTICAL: u32 = 2;

pub const ADD_GROUP: u32 = 1;
pub const ADD_SPLIT: u32 = 2;
pub const ADD_PANE: u32 = 3;
pub const WRAP_PANE: u32 = 4;
pub const ORIENT: u32 = 5;
pub const EQUALIZE: u32 = 6;
pub const REMOVE_PANE: u32 = 7;
pub const COLLAPSE: u32 = 8;
pub const REMOVE_SPLIT: u32 = 9;
pub const REMOVE_GROUP: u32 = 10;
pub const SET_GROUP: u32 = 11;
pub const FOCUS: u32 = 12;
pub const RESTORE_ZOOM: u32 = 13;
pub const SET_ZOOM: u32 = 14;
pub const SHOW_OVERVIEW: u32 = 15;
pub const HIDE_OVERVIEW: u32 = 16;
pub const REFRESH_OVERVIEW: u32 = 17;
pub const SET_FONT: u32 = 18;
pub const CLOSE_WINDOW: u32 = 19;
pub const BEEP: u32 = 20;
pub const FORGET_NODE: u32 = 21;
pub const SELECT_OVERVIEW: u32 = 22;

pub const NEW_GROUP: u32 = 1;
pub const SPLIT: u32 = 2;
pub const CLOSE_GROUP: u32 = 3;
pub const CLOSE_PANE: u32 = 4;
pub const SWITCH_GROUP: u32 = 5;
pub const SWITCH_GROUP_DIRECT: u32 = 6;
pub const CYCLE_PANE: u32 = 7;
pub const FOCUS_INDEX: u32 = 8;
pub const TOGGLE_ZOOM: u32 = 9;
pub const TOGGLE_OVERVIEW: u32 = 10;
pub const CHOOSE_PREVIEW: u32 = 11;
pub const CLOSE_OVERVIEW: u32 = 12;
pub const OVERVIEW_CYCLE: u32 = 13;
pub const FONT_ALL: u32 = 14;
pub const FONT_PANE: u32 = 15;
pub const FOCUS_CHANGED: u32 = 16;
pub const SELECT_GROUP: u32 = 17;
pub const UNZOOM: u32 = 18;
pub const ACTIVATE_NOTICE_PANE: u32 = 19;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MytermUiAction {
    pub kind: u32,
    pub a: u32,
    pub b: u32,
    pub c: u32,
    pub d: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MytermUiEntry {
    pub pane: u32,
    pub group: u32,
    pub pane_index: u32,
    pub font: u32,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MytermUiRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MytermUiState {
    pub group: u32,
    pub pane: u32,
    pub group_index: u32,
    pub groups: u32,
    pub panes: u32,
    pub zoom: u32,
    pub overview: u32,
    pub overview_selected: u32,
    pub font: u32,
}

#[derive(Debug)]
enum NodeKind {
    Pane {
        font: u32,
    },
    Split {
        orientation: u32,
        children: Vec<u32>,
    },
}
#[derive(Debug)]
struct Node {
    id: u32,
    parent: u32,
    kind: NodeKind,
}
#[derive(Debug)]
struct Group {
    id: u32,
    root: u32,
    focus: u32,
}
#[derive(Clone, Copy, Debug)]
struct Overview {
    origin: u32,
    selected: u32,
}
pub struct MytermUiModel {
    groups: Vec<Group>,
    nodes: std::collections::HashMap<u32,Node>,
    pane_count: usize,
    current: u32,
    next_id: u32,
    font: u32,
    zoom: u32,
    overview: Option<Overview>,
    actions: Vec<MytermUiAction>,
}
impl MytermUiModel {
    fn new(font: u32) -> Self {
        Self {
            groups: Vec::new(),
            nodes: std::collections::HashMap::new(),
            pane_count: 0,
            current: 0,
            next_id: 1,
            font: font.clamp(7, 30),
            zoom: 0,
            overview: None,
            actions: Vec::new(),
        }
    }
    fn alloc(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self
            .next_id
            .checked_add(1)
            .expect("MyTerm UI stable ID exhaustion");
        id
    }
    fn emit(&mut self, kind: u32, a: u32, b: u32, c: u32, d: u32) {
        self.actions.push(MytermUiAction { kind, a, b, c, d });
    }
    fn node(&self, id: u32) -> Option<&Node> {
        self.nodes.get(&id)
    }
    fn node_mut(&mut self, id: u32) -> Option<&mut Node> {
        self.nodes.get_mut(&id)
    }
    fn group(&self, id: u32) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }
    fn group_mut(&mut self, id: u32) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| g.id == id)
    }
    fn group_index(&self, id: u32) -> Option<usize> {
        self.groups.iter().position(|g| g.id == id)
    }
    fn children(&self, id: u32) -> &[u32] {
        match self.node(id).map(|n| &n.kind) {
            Some(NodeKind::Split { children, .. }) => children,
            _ => &[],
        }
    }
    fn children_mut(&mut self, id: u32) -> &mut Vec<u32> {
        match &mut self.node_mut(id).expect("model split").kind {
            NodeKind::Split { children, .. } => children,
            _ => unreachable!(),
        }
    }
    fn orientation(&self, id: u32) -> u32 {
        match self.node(id).map(|n| &n.kind) {
            Some(NodeKind::Split { orientation, .. }) => *orientation,
            _ => 0,
        }
    }
    fn parent(&self, id: u32) -> u32 {
        self.node(id).map_or(0, |n| n.parent)
    }
    fn index_of_child(&self, parent: u32, id: u32) -> usize {
        self.children(parent)
            .iter()
            .position(|&n| n == id)
            .expect("model child")
    }
    fn group_of(&self, id: u32) -> u32 {
        if !matches!(self.node(id).map(|n| &n.kind), Some(NodeKind::Pane { .. })) {
            return 0;
        }
        let mut root = id;
        while self.parent(root) != 0 {
            root = self.parent(root);
        }
        self.groups
            .iter()
            .find(|g| g.root == root)
            .map_or(0, |g| g.id)
    }
    fn panes_in(&self, g: u32) -> (Vec<u32>, usize) {
        let mut ids = Vec::new();
        let mut pending = Vec::new();
        if let Some(g) = self.group(g) { pending.push(g.root); }
        while let Some(id) = pending.pop() {
            match self.node(id).map(|n| &n.kind) {
                Some(NodeKind::Pane { .. }) => ids.push(id),
                Some(NodeKind::Split { children, .. }) => pending.extend(children.iter().rev()),
                None => {}
            }
        }
        let n = ids.len();
        (ids, n)
    }
    fn active(&self) -> u32 {
        #[cfg(test)]
        ACTIVE_LOOKUPS.with(|n| n.set(n.get() + 1));
        if let Some(g) = self.group(self.current) {
            if self.group_of(g.focus) == g.id {
                return g.focus;
            }
            let (ids, _) = self.panes_in(g.id);
            return ids[0];
        }
        0
    }
    fn total(&self) -> usize { self.pane_count }
    fn remove_node(&mut self, id: u32) {
        if self.nodes.remove(&id).is_some_and(|n|matches!(n.kind,NodeKind::Pane{..})) {
            self.pane_count=self.pane_count.checked_sub(1).expect("MyTerm UI pane count invariant");
        }
    }
    fn add_split_node(&mut self, parent: u32, orientation: u32) -> u32 {
        let id = self.alloc();
        self.nodes.insert(id,Node {
            id,
            parent,
            kind: NodeKind::Split {
                orientation,
                children: Vec::with_capacity(4),
            },
        });
        id
    }
    fn add_split(&mut self, parent: u32, orientation: u32, index: usize) -> u32 {
        let id = self.add_split_node(parent, orientation);
        self.children_mut(parent).insert(index, id);
        self.emit(ADD_SPLIT, id, parent, index as u32, orientation);
        id
    }
    fn add_pane(&mut self, parent: u32, index: usize, inherit: u32) -> u32 {
        let id = self.alloc();
        self.nodes.insert(id,Node {
            id,
            parent,
            kind: NodeKind::Pane { font: self.font },
        });
        self.pane_count=self.pane_count.checked_add(1).expect("MyTerm UI pane count invariant");
        self.children_mut(parent).insert(index, id);
        self.emit(ADD_PANE, id, parent, index as u32, inherit);
        id
    }
    fn set_focus(&mut self, id: u32) {
        let group = self.group_of(id);
        if group != self.current || group == 0 {
            return;
        }
        self.group_mut(group).unwrap().focus = id;
        self.emit(FOCUS, id, 0, 0, 0);
    }
    fn restore_zoom(&mut self) {
        if self.zoom != 0 {
            let pane = std::mem::take(&mut self.zoom);
            self.emit(RESTORE_ZOOM, pane, 0, 0, 0);
        }
    }
    fn set_group(&mut self, id: u32) {
        if self.group(id).is_none() {
            return;
        }
        if self.current == id {
            return;
        }
        self.restore_zoom();
        self.current = id;
        self.emit(SET_GROUP, id, 0, 0, 0);
        if self.overview.is_none() {
            let pane = self.active();
            self.set_focus(pane);
        }
    }
    fn hide_overview(&mut self) {
        if let Some(old) = self.overview.take() {
            self.emit(HIDE_OVERVIEW, 0, 0, 0, 0);
            let pane = if self.zoom != 0 {
                self.zoom
            } else if self.group_of(old.origin) == self.current {
                old.origin
            } else {
                self.active()
            };
            self.set_focus(pane);
        }
    }
    fn overview_entries(&self) -> (Vec<MytermUiEntry>, usize) {
        let mut result=Vec::with_capacity(self.total());
        let mut pending=Vec::new();
        for (gi,g) in self.groups.iter().enumerate(){
            let mut pi=0;
            pending.push(g.root);
            while let Some(id)=pending.pop(){
                match self.node(id).map(|n|&n.kind){
                    Some(NodeKind::Pane{font})=>{
                        result.push(MytermUiEntry{pane:id,group:gi as u32,pane_index:pi,font:*font});
                        pi+=1;
                    }
                    Some(NodeKind::Split{children,..})=>pending.extend(children.iter().rev()),
                    None=>{}
                }
            }
        }
        let n=result.len();(result,n)
    }
    fn refresh_overview(&mut self) {
        let Some(mut o) = self.overview else {
            return;
        };
        if self.group_of(o.origin) == 0 {
            o.origin = self.active();
        }
        if self.group_of(o.selected) == 0 {
            o.selected = o.origin;
        }
        if o.selected == 0 {
            o.selected = self.active();
        }
        self.overview = Some(o);
        self.emit(REFRESH_OVERVIEW, o.selected, 0, 0, 0);
    }
    // Adjacent navigation does not need a complete preview catalog.
    // Walk the same depth-first pane order and stop when the neighbor is known.
    fn adjacent_overview(&self, selected: u32, delta: i32) -> Option<(usize, u32)> {
        let mut pending = Vec::new();
        let mut first = None;
        let mut second = None;
        let mut previous = None;
        let mut seen = false;
        let mut index = 0;
        for g in &self.groups {
            pending.push(g.root);
            while let Some(id) = pending.pop() {
                match self.node(id).map(|n| &n.kind) {
                    Some(NodeKind::Pane { .. }) => {
                        let current = (index, id);
                        if seen && delta == 1 {
                            return Some(current);
                        }
                        if index == 0 { first = Some(current); }
                        if index == 1 { second = Some(current); }
                        if id == selected {
                            seen = true;
                            if delta == -1 && previous.is_some() {
                                return previous;
                            }
                        }
                        previous = Some(current);
                        index += 1;
                    }
                    Some(NodeKind::Split { children, .. }) => pending.extend(children.iter().rev()),
                    None => {}
                }
            }
        }
        if index < 2 { return None; }
        if delta == -1 { previous } else if seen { first } else { second }
    }
    fn cycle_overview(&mut self, delta: i32) {
        let Some(mut o) = self.overview else {
            return;
        };
        if delta == 0 { return; }
        if matches!(delta, -1 | 1) {
            let Some((next, pane)) = self.adjacent_overview(o.selected, delta) else { return; };
            o.selected = pane;
            self.overview = Some(o);
            self.emit(SELECT_OVERVIEW, next as u32, o.selected, 0, 0);
            return;
        }
        let (entries, n) = self.overview_entries();
        if n == 0 {
            return;
        }
        let i = entries[..n]
            .iter()
            .position(|e| e.pane == o.selected)
            .unwrap_or(0);
        let next = (i as i64 + delta as i64).rem_euclid(n as i64) as usize;
        if next == i {
            return;
        }
        o.selected = entries[next].pane;
        self.overview = Some(o);
        self.emit(SELECT_OVERVIEW, next as u32, o.selected, 0, 0);
    }
    fn new_group(&mut self, panes: usize, inherit: bool) {
        let needed = panes.checked_mul(2).and_then(|n| n.checked_add(2));
        if panes == 0 || needed.and_then(|n| u32::try_from(n).ok())
            .and_then(|n| self.next_id.checked_add(n)).is_none()
            || self.groups.try_reserve(1).is_err()
            || self.nodes.try_reserve(needed.unwrap_or(0)).is_err()
            || self.actions.try_reserve(panes.saturating_mul(4).saturating_add(16)).is_err()
        {
            self.emit(BEEP, 0, 0, 0, 0);
            return;
        }
        if self.overview.is_some() {
            self.hide_overview();
        }
        let inherit_id = if inherit { self.active() } else { 0 };
        let neighbor = self.group_index(self.current).map_or(0, |x| x + 1);
        self.restore_zoom();
        let gid = self.alloc();
        let orientation = if panes == 1 { HORIZONTAL } else { VERTICAL };
        let root = self.add_split_node(0, orientation);
        let index = if inherit { neighbor } else { self.groups.len() };
        self.groups.insert(
            index,
            Group {
                id: gid,
                root,
                focus: 0,
            },
        );
        self.emit(ADD_GROUP, gid, root, index as u32, orientation);
        let mut first = 0;
        if panes == 1 {
            first = self.add_pane(root, 0, inherit_id);
        } else {
            let mut cols = 1;
            while cols < panes.div_ceil(cols) {
                cols += 1;
            }
            let mut count = 0;
            while count < panes {
                let row = self.add_split(root, HORIZONTAL, self.children(root).len());
                for col in 0..cols {
                    if count == panes {
                        break;
                    }
                    let pane = self.add_pane(row, col, 0);
                    if first == 0 {
                        first = pane;
                    }
                    count += 1;
                }
                self.emit(EQUALIZE, row, 0, 0, 0);
            }
            self.emit(EQUALIZE, root, 0, 0, 0);
        }
        self.group_mut(gid).unwrap().focus = first;
        self.set_group(gid);
        if self.active() != first {
            self.set_focus(first);
        }
    }
    fn split(&mut self, orientation: u32) {
        let active = self.active();
        if active == 0
            || self.next_id.checked_add(2).is_none()
            || self.nodes.try_reserve(2).is_err()
            || !matches!(orientation, HORIZONTAL | VERTICAL)
        {
            self.emit(BEEP, 0, 0, 0, 0);
            return;
        }
        if self.overview.is_some() {
            self.hide_overview();
        }
        self.restore_zoom();
        let parent = self.parent(active);
        let index = self.index_of_child(parent, active);
        let new;
        if self.orientation(parent) == orientation || self.children(parent).len() == 1 {
            if let NodeKind::Split { orientation: o, .. } = &mut self.node_mut(parent).unwrap().kind
            {
                *o = orientation;
            }
            self.emit(ORIENT, parent, orientation, 0, 0);
            new = self.add_pane(parent, index + 1, 0);
            self.emit(EQUALIZE, parent, 0, 0, 0);
        } else {
            let nested = self.add_split_node(parent, orientation);
            self.children_mut(parent)[index] = nested;
            self.node_mut(active).unwrap().parent = nested;
            self.children_mut(nested).push(active);
            self.emit(WRAP_PANE, nested, parent, active, orientation);
            new = self.add_pane(nested, 1, 0);
            self.emit(EQUALIZE, nested, 0, 0, 0);
        }
        self.set_focus(new);
    }
    fn collect_remove(&mut self, id: u32) {
        let mut pending = vec![(id, false)];
        while let Some((id, remove)) = pending.pop() {
            if remove {
                self.remove_node(id);
                self.emit(FORGET_NODE, id, 0, 0, 0);
            } else {
                pending.push((id, true));
                pending.extend(self.children(id).iter().rev().map(|&child| (child, false)));
            }
        }
    }

    fn close_group(&mut self, id: u32) {
        let Some(index) = self.group_index(id) else {
            return;
        };
        self.restore_zoom();
        let root = self.groups[index].root;
        self.groups.remove(index);
        self.collect_remove(root);
        self.emit(REMOVE_GROUP, id, root, 0, 0);
        if self.groups.is_empty() {
            self.current = 0;
            self.overview = None;
            self.emit(CLOSE_WINDOW, 0, 0, 0, 0);
            return;
        }
        if self.current == id {
            self.current = self.groups[index.min(self.groups.len() - 1)].id;
            self.emit(SET_GROUP, self.current, 0, 0, 0);
        }
        if self.overview.is_some() {
            self.refresh_overview();
        } else {
            self.set_focus(self.active());
        }
    }
    fn close_pane(&mut self, requested: u32) {
        let pane = if requested != 0 {
            requested
        } else {
            self.overview.map_or_else(|| self.active(), |o| o.selected)
        };
        let group = self.group_of(pane);
        if group == 0 {
            return;
        }
        self.restore_zoom();
        let (_, count) = self.panes_in(group);
        if count <= 1 {
            self.close_group(group);
            return;
        }
        let root = self.group(group).unwrap().root;
        let mut parent = self.parent(pane);
        let at = self.index_of_child(parent, pane);
        self.children_mut(parent).remove(at);
        self.remove_node(pane);
        self.emit(REMOVE_PANE, pane, 0, 0, 0);
        while parent != root && self.children(parent).len() <= 1 {
            let grand = self.parent(parent);
            let index = self.index_of_child(grand, parent);
            if let Some(&child) = self.children(parent).first() {
                self.children_mut(grand)[index] = child;
                self.node_mut(child).unwrap().parent = grand;
                self.emit(COLLAPSE, parent, grand, child, 0);
            } else {
                self.children_mut(grand).remove(index);
                self.emit(REMOVE_SPLIT, parent, 0, 0, 0);
            }
            self.remove_node(parent);
            parent = grand;
        }
        if self.group(group).unwrap().focus == pane {
            let (ids, _) = self.panes_in(group);
            self.group_mut(group).unwrap().focus = ids[0];
        }
        if self.overview.is_some() {
            self.refresh_overview();
        } else {
            self.set_focus(self.active());
        }
    }
    fn toggle_zoom(&mut self) {
        if self.zoom != 0 {
            self.restore_zoom();
            return;
        }
        let active = self.active();
        let (_, n) = self.panes_in(self.current);
        if active == 0 || n <= 1 {
            return;
        }
        self.zoom = active;
        self.emit(
            SET_ZOOM,
            self.group(self.current).unwrap().root,
            active,
            0,
            0,
        );
        self.set_focus(active);
    }
    fn toggle_overview(&mut self) {
        if self.overview.is_some() {
            self.hide_overview();
            return;
        }
        let active = self.active();
        if active == 0 {
            return;
        }
        self.overview = Some(Overview {
            origin: active,
            selected: active,
        });
        self.refresh_overview();
        self.emit(SHOW_OVERVIEW, 0, 0, 0, 0);
    }
    fn choose_preview(&mut self, id: u32) {
        if self.overview.is_none() {
            return;
        }
        let group = self.group_of(id);
        if group == 0 {
            return;
        }
        self.hide_overview();
        self.restore_zoom();
        self.set_group(group);
        self.set_focus(id);
        if self.panes_in(group).1 > 1 {
            self.toggle_zoom();
        }
    }
    fn font_all(&mut self, step: i32) {
        self.font = if step == 0 {
            12
        } else {
            (self.font as i64 + step as i64).clamp(7, 30) as u32
        };
        let mut ids = Vec::new();
        for node in self.nodes.values_mut() {
            if let NodeKind::Pane { font } = &mut node.kind {
                if *font != self.font {
                    *font = self.font;
                    ids.push(node.id);
                }
            }
        }
        for id in &ids {
            self.emit(SET_FONT, *id, self.font, 0, 0);
        }
    }
    fn font_pane(&mut self, id: u32, step: i32) {
        if let Some(Node {
            kind: NodeKind::Pane { font },
            ..
        }) = self.node_mut(id)
        {
            let next = (*font as i64 + step as i64).clamp(7, 30) as u32;
            if *font != next {
                *font = next;
                self.emit(SET_FONT, id, next, 0, 0);
            }
        }
    }
    fn state(&self) -> MytermUiState {
        let pane = self.active();
        MytermUiState {
            group: self.current,
            pane,
            group_index: self.group_index(self.current).map_or(0, |v| v as u32),
            groups: self.groups.len() as u32,
            panes: self.total() as u32,
            zoom: self.zoom,
            overview: u32::from(self.overview.is_some()),
            overview_selected: self.overview.map_or(0, |o| o.selected),
            font: self.font,
        }
    }
    fn finish_projection(&mut self) {
        // The borrowed C action batch has just been consumed. Ordinary
        // projection retains capacity; a genuinely huge removed topology
        // must not leave an equally huge idle action/model reservation.
        self.actions.clear();
        if self.actions.capacity()>256 && self.actions.capacity()/4>self.nodes.len() {
            self.actions=Vec::new();
        }
        if self.groups.capacity()>256 && self.groups.len()<self.groups.capacity()/4 {
            let mut compact=Vec::new();
            if compact.try_reserve_exact(self.groups.len()).is_ok(){
                compact.append(&mut self.groups);self.groups=compact;
            }
        }
        if self.nodes.capacity()>256 && self.nodes.len()<self.nodes.capacity()/4 {
            let mut compact=std::collections::HashMap::new();
            if compact.try_reserve(self.nodes.len()).is_ok(){
                compact.extend(self.nodes.drain());self.nodes=compact;
            }
        }
    }
    fn event(&mut self, kind: u32, id: u32, arg: i32) {
        self.actions.clear();
        match kind {
            NEW_GROUP => self.new_group(arg.max(0) as usize, id != 0),
            SPLIT => self.split(arg as u32),
            CLOSE_GROUP => self.close_group(if id == 0 { self.current } else { id }),
            CLOSE_PANE => self.close_pane(id),
            SWITCH_GROUP | SWITCH_GROUP_DIRECT => {
                if kind == SWITCH_GROUP && self.overview.is_some() {
                    self.cycle_overview(arg);
                } else if !self.groups.is_empty() {
                    let i = self.group_index(self.current).unwrap_or(0);
                    let next =
                        (i as i64 + arg as i64).rem_euclid(self.groups.len() as i64) as usize;
                    self.set_group(self.groups[next].id);
                }
            }
            ACTIVATE_NOTICE_PANE => {
                let group=self.group_of(id);
                if group!=0 {
                    self.hide_overview();
                    if self.zoom!=id { self.restore_zoom(); }
                    self.set_group(group);
                    self.set_focus(id);
                }
            }
            SELECT_GROUP => self.set_group(id),
            UNZOOM => self.restore_zoom(),
            CYCLE_PANE => {
                self.restore_zoom();
                let (ids, n) = self.panes_in(self.current);
                if n > 0 {
                    // Topology and focus cannot change during this immutable
                    // search; resolve the active owner only once.
                    let active = self.active();
                    let i = ids[..n]
                        .iter()
                        .position(|&p| p == active)
                        .unwrap_or(0);
                    self.set_focus(ids[(i as i64 + arg as i64).rem_euclid(n as i64) as usize]);
                }
            }
            FOCUS_INDEX => {
                self.restore_zoom();
                let (ids, n) = self.panes_in(self.current);
                if arg >= 0 && (arg as usize) < n {
                    self.set_focus(ids[arg as usize]);
                }
            }
            TOGGLE_ZOOM => self.toggle_zoom(),
            TOGGLE_OVERVIEW => self.toggle_overview(),
            CHOOSE_PREVIEW => self.choose_preview(id),
            CLOSE_OVERVIEW => self.hide_overview(),
            OVERVIEW_CYCLE => self.cycle_overview(arg),
            FONT_ALL => self.font_all(arg),
            FONT_PANE => self.font_pane(id, arg),
            FOCUS_CHANGED => {
                if self.overview.is_none()
                    && self.group_of(id) == self.current
                    && self.current != 0
                    && (self.zoom == 0 || self.zoom == id)
                {
                    self.group_mut(self.current).unwrap().focus = id;
                }
            }
            _ => {}
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn myterm_ui_new(font: u32) -> *mut MytermUiModel {
    Box::into_raw(Box::new(MytermUiModel::new(font)))
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_free(model: *mut MytermUiModel) {
    if !model.is_null() {
        drop(unsafe { Box::from_raw(model) });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_event(
    model: *mut MytermUiModel,
    kind: u32,
    id: u32,
    arg: i32,
    out: *mut *const MytermUiAction,
) -> usize {
    let Some(model) = (unsafe { model.as_mut() }) else {
        return 0;
    };
    if out.is_null() { return 0; }
    model.event(kind, id, arg);
    unsafe { *out = model.actions.as_ptr(); }
    model.actions.len()
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_finish_event(model:*mut MytermUiModel) {
    if let Some(model)=unsafe{model.as_mut()} {model.finish_projection();}
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_state(
    model: *const MytermUiModel,
    out: *mut MytermUiState,
) -> c_int {
    let Some(model) = (unsafe { model.as_ref() }) else {
        return 0;
    };
    let Some(out) = (unsafe { out.as_mut() }) else {
        return 0;
    };
    *out = model.state();
    1
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_group_panes(
    model: *const MytermUiModel,
    group: u32,
    out: *mut u32,
    capacity: usize,
) -> usize {
    let Some(model) = (unsafe { model.as_ref() }) else {
        return 0;
    };
    let (ids, n) = model.panes_in(if group == 0 { model.current } else { group });
    if !out.is_null() && capacity >= n {
        unsafe {
            std::ptr::copy_nonoverlapping(ids.as_ptr(), out, n);
        }
    }
    n
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_group_id(model: *const MytermUiModel, index: u32) -> u32 {
    let Some(model) = (unsafe { model.as_ref() }) else {
        return 0;
    };
    model.groups.get(index as usize).map_or(0, |g| g.id)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_pane_font(model: *const MytermUiModel, pane: u32) -> u32 {
    let Some(model) = (unsafe { model.as_ref() }) else {
        return 12;
    };
    match model.node(pane).map(|n| &n.kind) {
        Some(NodeKind::Pane { font }) => *font,
        _ => model.font,
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_overview_entries(
    model: *const MytermUiModel,
    out: *mut MytermUiEntry,
    capacity: usize,
) -> usize {
    let Some(model) = (unsafe { model.as_ref() }) else {
        return 0;
    };
    if out.is_null() {return model.total();}
    let (entries, n) = model.overview_entries();
    if !out.is_null() && capacity >= n {
        unsafe {
            std::ptr::copy_nonoverlapping(entries.as_ptr(), out, n);
        }
    }
    n
}
// Fixed preview geometry. Groups share a row when they fit, and wrap as
// a block otherwise. Geometry is in scroll-content coordinates, independent
// of count; preview pixels preserve the window aspect ratio.
fn grouped_cards(entries: &[MytermUiEntry], width:i32, height:i32, header:i32,
                 panes:&mut [MytermUiRect], groups:&mut [MytermUiRect])->i32 {
    // Qt provides the measured section-label extent. Bound it independently
    // of viewport shape so large system fonts cannot clip group titles or
    // overflow the scroll-content coordinate arithmetic.
    let header=header.clamp(1,4096);
    if panes.len() < entries.len() { return 4; }
    let w=width.max(0);
    if w<4||height<=0{panes.fill(MytermUiRect::default());groups.fill(MytermUiRect::default());return 4;}
    // Four or five columns retain three or four full, useful rows in the viewport.
    let cols=if w>=800 {5} else {4};
    let step=(w/cols).max(1);
    let card_w=(step-if step>=12{3}else{0}).max(1);
    let ph=((i64::from((card_w-2).max(1))*i64::from(height.max(1)))/i64::from(w.max(1))).clamp(1,i64::from(i32::MAX-header-10)) as i32;
    let ch=ph+2;
    let mut y=0i64; let mut col=0i32; let mut i=0;
    let clamp=|v:i64| v.min(i64::from(i32::MAX-ch-header)).max(0) as i32;
    while i<entries.len() {
        let g=entries[i].group as usize;
        if g>=groups.len() { break; }
        let n=entries[i..].partition_point(|e| e.group as usize==g);
        if n==0 { break; }
        let ncols=n.min(cols as usize) as i32;
        if col+ncols>cols { y+=i64::from(ch)+i64::from(header)+8; col=0; }
        let rows=n.div_ceil(cols as usize);
        groups[g]=MytermUiRect{x:col*step,y:clamp(y),w:ncols*step,h:(i64::from(ch)*rows as i64+i64::from(header)).min(i64::from(i32::MAX-clamp(y))) as i32};
        for (j,p) in panes[i..i+n].iter_mut().enumerate() {
            *p=MytermUiRect{x:(col+(j%cols as usize) as i32)*step,y:clamp(y+i64::from(header)+i64::from(ch)*(j/cols as usize) as i64),w:card_w,h:ch};
        }
        i+=n;
        if rows>1 { y+=i64::from(ch)*rows as i64+i64::from(header)+8;col=0; }
        else {col+=ncols;}
    }
    cols
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_group_cards(entries:*const MytermUiEntry,count:usize,
    width:i32,height:i32,header:i32,panes:*mut MytermUiRect,groups:*mut MytermUiRect,capacity:usize)->i32{
    if entries.is_null()||panes.is_null()||groups.is_null(){return 4;}
    let input=unsafe{std::slice::from_raw_parts(entries,count)};
    if input.last().is_some_and(|e| e.group as usize>=capacity){return 4;}
    grouped_cards(input,width,height,header,
        unsafe{std::slice::from_raw_parts_mut(panes,count)},
        unsafe{std::slice::from_raw_parts_mut(groups,capacity)})
}
// Arrow navigation follows the actual compact card geometry. Tab retains
// stable model order; no wrap into an arbitrary distant row on arrow edges.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_card_neighbor(rects:*const MytermUiRect,count:usize,
    selected:usize,direction:u8)->i32{
    if rects.is_null()||selected>=count||direction>3{return 0;}
    let r=unsafe{std::slice::from_raw_parts(rects,count)};
    let center=|a:MytermUiRect|(i64::from(a.x)*2+i64::from(a.w),i64::from(a.y)*2+i64::from(a.h));
    let (sx,sy)=center(r[selected]);let mut best=None;
    for (i,&a) in r.iter().enumerate(){
        if i==selected||a.w<=0||a.h<=0{continue;}
        let (x,y)=center(a);
        let (forward,cross)=match direction{0=>(sx-x,y-sy),1=>(x-sx,y-sy),2=>(sy-y,x-sx),_=>(y-sy,x-sx)};
        if forward<=0{continue;}
        let score=forward.saturating_mul(forward).saturating_add(cross.saturating_mul(cross).saturating_mul(4));
        if best.is_none_or(|(s,_)|score<s){best=Some((score,i));}
    }
    best.map_or(0,|(_,i)|i as i32-selected as i32)
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn myterm_ui_hit_card(
    rects: *const MytermUiRect,
    count: usize,
    x: i32,
    y: i32,
) -> i32 {
    if rects.is_null() {
        return -1;
    }
    let rects = unsafe { std::slice::from_raw_parts(rects, count) };
    rects
        .iter()
        .position(|r| {
            r.w > 0
                && r.h > 0
                && x >= r.x
                && y >= r.y
                && i64::from(x) < i64::from(r.x) + i64::from(r.w)
                && i64::from(y) < i64::from(r.y) + i64::from(r.h)
        })
        .map_or(-1, |i| i as i32)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn adjacent_overview_preserves_catalog_order_and_signed_cycle_actions() {
        fn compare(m: &mut MytermUiModel) {
            let entries = m.overview_entries().0;
            let origin = m.active();
            for selected in entries.iter().map(|e| e.pane).chain([0, u32::MAX]) {
                for delta in [i32::MIN, -100, -7, -2, -1, 0, 1, 2, 7, 100, i32::MAX] {
                    m.overview = Some(Overview { origin, selected });
                    m.actions.clear();
                    let i = entries.iter().position(|e| e.pane == selected).unwrap_or(0);
                    let expected = if entries.is_empty() { None } else {
                        let next = (i as i64 + i64::from(delta)).rem_euclid(entries.len() as i64) as usize;
                        (next != i).then(|| (next as u32, entries[next].pane))
                    };
                    m.cycle_overview(delta);
                    match expected {
                        Some((next, pane)) => {
                            assert_eq!(m.overview.unwrap().selected, pane);
                            assert_eq!(m.actions, [MytermUiAction { kind: SELECT_OVERVIEW, a: next, b: pane, c: 0, d: 0 }]);
                        }
                        None => {
                            assert_eq!(m.overview.unwrap().selected, selected);
                            assert!(m.actions.is_empty());
                        }
                    }
                    assert_eq!(m.overview.unwrap().origin, origin);
                    assert_eq!(m.active(), origin);
                }
            }
            m.overview = None;
        }
        for groups in 0..=7 {
            for panes in [1, 2, 3, 7, 16, 48] {
                let mut m = MytermUiModel::new(12);
                for _ in 0..groups { m.event(NEW_GROUP, 0, panes); }
                compare(&mut m);
                if groups > 0 {
                    // A nonuniform nested tree (not only initial rectangular panes).
                    for n in 0..16 {
                        m.event(if n % 7 == 0 { CLOSE_PANE } else { SPLIT }, 0, if n % 2 == 0 { 1 } else { 2 });
                    }
                    compare(&mut m);
                }
            }
        }
        let mut m = MytermUiModel::new(12);
        m.event(NEW_GROUP, 0, 2);
        m.actions.clear();
        m.cycle_overview(1);
        assert!(m.actions.is_empty());
        assert!(m.overview.is_none());
    }
    #[test]
    fn cycle_pane_resolves_active_owner_once_for_large_group() {
        let mut m=MytermUiModel::new(12);
        // Group lookup is not a constant-offset array index. Make repeated
        // lookups cross ordinary groups, and place the focus last in a wide group.
        for _ in 0..128 { m.event(NEW_GROUP,0,1); }
        m.event(NEW_GROUP,0,512);
        let (ids,n)=m.panes_in(m.current);
        assert_eq!(n,512);
        m.event(FOCUS_INDEX,0,511);
        assert_eq!(m.active(),ids[511]);
        ACTIVE_LOOKUPS.with(|n| n.set(0));
        m.event(CYCLE_PANE,0,1);
        let calls=ACTIVE_LOOKUPS.with(|n| n.get());
        eprintln!("MYTERM_CYCLE_OWNER_LOOKUPS actual={calls} panes={}",ids.len());
        assert_eq!(calls,1);
        assert_eq!(m.active(),ids[0]);
        assert_eq!(m.actions,[MytermUiAction{kind:FOCUS,a:ids[0],b:0,c:0,d:0}]);
        // Reverse and large signed deltas retain exact wrap semantics.
        m.event(CYCLE_PANE,0,-1);
        assert_eq!(m.active(),ids[511]);
        let i=(511i64+i64::from(i32::MIN)).rem_euclid(n as i64) as usize;
        m.event(CYCLE_PANE,0,i32::MIN);
        assert_eq!(m.active(),ids[i]);
        assert_invariants(&m);
        let mut empty=MytermUiModel::new(12);
        empty.event(CYCLE_PANE,0,1);
        assert_eq!(empty.active(),0);
        assert!(empty.actions.is_empty());
    }
    #[test]
    fn notice_targets_stable_live_panes_only() {
        let mut m=MytermUiModel::new(12);
        m.event(NEW_GROUP,0,2);
        let first=m.active();
        m.event(NEW_GROUP,0,2);
        let second=m.active();
        m.event(TOGGLE_OVERVIEW,0,0);
        m.event(ACTIVATE_NOTICE_PANE,first,0);
        assert_eq!(m.active(),first);
        assert!(m.overview.is_none());
        m.event(ACTIVATE_NOTICE_PANE,second,0);
        assert_eq!(m.active(),second);
        m.event(TOGGLE_ZOOM,0,0);
        assert_eq!(m.zoom,second);
        m.event(ACTIVATE_NOTICE_PANE,second,0);
        assert_eq!(m.zoom,second);
        m.event(ACTIVATE_NOTICE_PANE,first,0);
        assert_eq!(m.zoom,0);
        m.event(CLOSE_PANE,first,0);
        let replacement=m.active();
        m.event(ACTIVATE_NOTICE_PANE,first,0);
        assert_eq!(m.active(),replacement);
        assert!(m.actions.is_empty());
        assert_invariants(&m);
    }
    fn assert_invariants(m: &MytermUiModel) {
        let mut seen = std::collections::HashSet::new();
        fn walk(
            m: &MytermUiModel,
            id: u32,
            parent: u32,
            seen: &mut std::collections::HashSet<u32>,
        ) {
            assert!(seen.insert(id));
            let n = m.node(id).unwrap();
            assert_eq!(n.parent, parent);
            if let NodeKind::Split { children, .. } = &n.kind {
                assert!(!children.is_empty());
                if parent != 0 {
                    assert!(children.len() > 1 || m.groups.iter().any(|g| g.root == parent));
                }
                for child in children {
                    walk(m, *child, id, seen);
                }
            }
        }
        for g in &m.groups {
            walk(m, g.root, 0, &mut seen);
            let (_, n) = m.panes_in(g.id);
            assert!(n>0);
            assert_eq!(m.group_of(g.focus), g.id);
        }
        assert_eq!(seen.len(), m.nodes.len());
        let direct=m.nodes.values().filter(|n|matches!(n.kind,NodeKind::Pane{..})).count();
        let dfs:usize=m.groups.iter().map(|g|m.panes_in(g.id).1).sum();
        assert_eq!(m.total(),direct);assert_eq!(m.total(),dfs);
        assert_eq!(m.state().panes as usize,direct);
        assert_eq!(m.groups.is_empty(), m.current == 0);
        assert!(m.current == 0 || m.group(m.current).is_some());
        if m.zoom != 0 {
            assert_eq!(m.group_of(m.zoom), m.current);
            assert_eq!(m.zoom, m.active());
        }
        if let Some(o) = m.overview {
            assert_ne!(m.group_of(o.selected), 0);
            assert_ne!(m.group_of(o.origin), 0);
        }
    }
    #[test]
    fn stale_events_and_randomized_topology() {
        let mut m = MytermUiModel::new(12);
        m.event(NEW_GROUP, 0, 2);
        m.event(TOGGLE_ZOOM, 0, 0);
        let zoom = m.zoom;
        m.event(CLOSE_GROUP, u32::MAX, 0);
        assert_eq!(m.zoom, zoom);
        assert!(m.actions.is_empty());
        let mut seed = 0xabcdef12u32;
        for _ in 0..4000 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            if m.groups.is_empty() {
                m.event(NEW_GROUP, 0, 1);
            }
            let (entries, n) = m.overview_entries();
            let p = entries[seed as usize % n].pane;
            let group = m.groups[seed as usize % m.groups.len()].id;
            match (seed >> 16) % 13 {
                0 => m.event(NEW_GROUP, 0, (seed % 4 + 1) as i32),
                1 => m.event(SPLIT, 0, (seed % 2 + 1) as i32),
                2 => m.event(CLOSE_GROUP, group, 0),
                3 => m.event(CLOSE_PANE, p, 0),
                4 => m.event(SWITCH_GROUP, 0, 1),
                5 => m.event(CYCLE_PANE, 0, -1),
                6 => m.event(TOGGLE_ZOOM, 0, 0),
                7 => m.event(TOGGLE_OVERVIEW, 0, 0),
                8 => m.event(CHOOSE_PREVIEW, p, 0),
                9 => m.event(OVERVIEW_CYCLE, 0, -1),
                10 => m.event(FOCUS_CHANGED, p, 0),
                11 => m.event(FONT_ALL, 0, 2),
                _ => m.event(CLOSE_PANE, u32::MAX, 0),
            }
            assert_invariants(&m);
        }
    }
    #[test]
    fn group_split_close_and_overview_state() {
        let mut m = MytermUiModel::new(12);
        m.event(NEW_GROUP, 0, 1);
        let first = m.active();
        m.event(SPLIT, 0, HORIZONTAL as i32);
        let second = m.active();
        assert_ne!(first, second);
        m.event(SPLIT, 0, VERTICAL as i32);
        let third = m.active();
        m.event(TOGGLE_ZOOM, 0, 0);
        assert_eq!(m.zoom, third);
        m.event(TOGGLE_OVERVIEW, 0, 0);
        assert_eq!(m.overview.unwrap().selected, third);
        m.event(OVERVIEW_CYCLE, 0, -1);
        assert_eq!(m.overview.unwrap().selected, second);
        m.event(CHOOSE_PREVIEW, second, 0);
        assert!(m.overview.is_none());
        assert_eq!(m.active(), second);
        assert_eq!(m.zoom, second);
        m.event(CLOSE_PANE, third, 0);
        assert_eq!(m.total(), 2);
        assert!(m.node(third).is_none());
        assert_eq!(m.zoom, 0);
        m.event(NEW_GROUP, 1, 4);
        assert_eq!(m.groups.len(), 2);
        assert_eq!(m.total(), 6);
        m.event(FONT_ALL, 0, 2);
        assert_eq!(m.font, 14);
        m.event(FONT_PANE, m.active(), -1);
        assert_eq!(m.state().font, 14);
        assert_invariants(&m);
        m.event(CLOSE_GROUP, 0, 0);
        assert_eq!(m.total(), 2);
        assert_invariants(&m);
        m.event(CLOSE_GROUP, 0, 0);
        assert!(m.groups.is_empty());
        assert_eq!(m.actions.last().unwrap().kind, CLOSE_WINDOW);
        assert_invariants(&m);
    }
    #[test]
    fn dynamic_topology_and_projection_ids() {
        let mut m = MytermUiModel::new(12);
        m.event(NEW_GROUP, 0, 64);
        for _ in 0..105 { m.event(NEW_GROUP,0,1); }
        assert_eq!(m.total(),169);
        assert_eq!(m.groups.len(),106);
        m.event(FONT_ALL,0,1);
        assert_eq!(m.actions.len(),169);
        assert_eq!(m.overview_entries().1,169);
        assert_invariants(&m);
        let g=m.groups[0].id;
        m.event(CLOSE_GROUP,g,0);
        assert_eq!(m.total(),105);
        assert_invariants(&m);
        let old=m.total();
        m.next_id=u32::MAX-1;
        m.event(SPLIT,0,2);
        assert_eq!(m.total(),old);
    }
    #[test]
    fn action_receipt_releases_removed_large_topology_capacity(){
        let mut m=MytermUiModel::new(12);
        m.event(NEW_GROUP,0,512);m.finish_projection();
        let old_nodes=m.nodes.capacity();let old_actions=m.actions.capacity();
        assert!(old_nodes>256&&old_actions>256);
        m.event(NEW_GROUP,0,1);m.finish_projection();
        let old=m.groups[0].id;
        m.event(CLOSE_GROUP,old,0);
        assert!(m.actions.len()>512);
        m.finish_projection();
        assert_eq!(m.total(),1);assert!(m.nodes.capacity()<old_nodes/4);assert!(m.actions.capacity()<old_actions/4);
        m.event(SPLIT,0,HORIZONTAL as i32);m.finish_projection();
        let cap=m.actions.capacity();
        for _ in 0..20 {m.event(CYCLE_PANE,0,1);m.finish_projection();assert_eq!(m.actions.capacity(),cap);}
        assert_invariants(&m);
    }
    #[test]
    fn extreme_overview_geometry_is_bounded_and_safe(){
        let entries:Vec<_>=(0..64).map(|i|MytermUiEntry{pane:i+1,group:i/17,pane_index:i%17,font:12}).collect();
        let mut panes=vec![MytermUiRect::default();entries.len()];let mut groups=vec![MytermUiRect::default();4];
        for (w,h) in [(0,0),(1,1),(3,500),(5,50),(20,5),(160,100),(100,1600),(8192,100),(100,8192),(3840,2160)]{
            grouped_cards(&entries,w,h,22,&mut panes,&mut groups);
            for (i,p) in panes.iter().enumerate(){
                assert!(p.x>=0&&p.y>=0&&p.w>=0&&p.h>=0&&p.x+p.w<=w);
                if w>=4&&h>0{assert!(p.w>0&&p.h>0);for b in &panes[..i]{assert!(p.x+p.w<=b.x||b.x+b.w<=p.x||p.y+p.h<=b.y||b.y+b.h<=p.y);}}
            }
        }
    }
    #[test]
    fn overview_header_scales_without_changing_cards_or_overlapping_rows() {
        let entries:Vec<_>=(0..23).map(|i|MytermUiEntry{pane:i+1,group:i/7,pane_index:i%7,font:12}).collect();
        let mut panes=vec![MytermUiRect::default();entries.len()];let mut groups=vec![MytermUiRect::default();4];
        for (w,h) in [(160,24),(240,60),(997,617)]{
            grouped_cards(&entries,w,h,22,&mut panes,&mut groups);
            let card=(panes[0].w,panes[0].h);
            for header in [32,64,128,4096]{
                grouped_cards(&entries,w,h,header,&mut panes,&mut groups);
                for (i,p) in panes.iter().enumerate(){
                    let group=groups[entries[i].group as usize];
                    assert_eq!((p.w,p.h),card);
                    assert!(p.x>=group.x&&p.x+p.w<=group.x+group.w&&p.y>=group.y+header&&p.y+p.h<=group.y+group.h);
                    for b in &panes[..i]{assert!(p.x+p.w<=b.x||b.x+b.w<=p.x||p.y+p.h<=b.y||b.y+b.h<=p.y);}
                }
            }
        }
    }
    #[test]
    fn fixed_group_cards_same_aspect_and_scroll_geometry(){
        for counts in [&[1usize][..],&[4][..],&[5][..],&[16][..],&[17][..],&[30][..],&[1,3,2][..],&[1,1,1,1][..],&[64,105][..]]{
            let mut entries=Vec::new();
            for (g,&n) in counts.iter().enumerate(){for p in 0..n{
                entries.push(MytermUiEntry{pane:entries.len()as u32+1,group:g as u32,pane_index:p as u32,font:12});
            }}
            let mut panes=vec![MytermUiRect::default();entries.len()];let mut groups=panes.clone();
            for (w,h) in [(997,617),(160,100),(1536,864)]{
                grouped_cards(&entries,w,h,22,&mut panes,&mut groups);
                for (i,p) in panes.iter().enumerate(){
                    assert_eq!((p.w,p.h),(panes[0].w,panes[0].h));
                    assert!(((p.h-2) as i64*w as i64-(p.w-2) as i64*h as i64).abs()<w as i64);
                    for b in &panes[..i]{assert!(p.x+p.w<=b.x||b.x+b.w<=p.x||p.y+p.h<=b.y||b.y+b.h<=p.y);}
                }
            }
        }
    }
}
