//! Editor core model (Level 1, Phase 9): the GUI-agnostic half of an
//! editor — a scene document, selection, undo/redo command history,
//! inspector queries, viewport picking, play-mode snapshots and
//! text round-trip serialization.
//!
//! This module deliberately has **no GUI/windowing dependencies**: an
//! editor shell (immediate-mode UI, web UI, or a native app) drives a
//! [`EditorSession`] and renders [`SceneDocument`] / [`NodeInfo`]
//! views. The simulation itself still runs in the game through
//! `ferrum-core` ECS/scene APIs; [`SceneDocument::apply_to_world`]
//! materializes the document into a [`World`], and
//! [`SceneDocument::capture_from_world`] reads it back.
//!
//! Node identity is by stable `u32` id (never by Vec position), parents
//! reference ids, and the parent graph is kept acyclic: reparenting a
//! node under its own descendant is rejected.

use std::collections::HashMap;

use ferrum_ecs::{Entity, World};
use ferrum_math::{Mat4, Quat, Transform as MathTransform, Vec3, Vec4};

use crate::builtin::{Name, Transform as BuiltinTransform};
use crate::scene::{
    attach, children_of as scene_children_of, parent_of, propagate_world_transforms,
    world_transform_of,
};

#[derive(Debug)]
pub enum EditorError {
    UnknownNode(u32),
    InvalidParent(u32),
    Cycle,
    Parse(String),
}

impl std::fmt::Display for EditorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownNode(id) => write!(f, "unknown scene node {id}"),
            Self::InvalidParent(id) => write!(f, "unknown parent node {id}"),
            Self::Cycle => write!(f, "reparenting would create a cycle"),
            Self::Parse(m) => write!(f, "scene document parse error: {m}"),
        }
    }
}

impl std::error::Error for EditorError {}

/// One node of the editable scene document.
#[derive(Debug, Clone, PartialEq)]
pub struct SceneNode {
    pub id: u32,
    pub name: String,
    pub parent: Option<u32>,
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub visible: bool,
}

impl SceneNode {
    pub fn new(id: u32, name: impl Into<String>) -> Self {
        Self {
            id,
            name: name.into(),
            parent: None,
            translation: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            scale: Vec3::ONE,
            visible: true,
        }
    }

    pub fn transform(&self) -> MathTransform {
        MathTransform::from_trs(self.translation, self.rotation, self.scale)
    }
}

/// The editable scene: flat node list + parent-by-id links.
/// Equality compares node content only (not the id counter), which is
/// what dirty-tracking needs.
#[derive(Debug, Clone)]
pub struct SceneDocument {
    pub nodes: Vec<SceneNode>,
    next_id: u32,
}

impl Default for SceneDocument {
    fn default() -> Self {
        Self {
            nodes: Vec::new(),
            next_id: 1,
        }
    }
}

impl PartialEq for SceneDocument {
    fn eq(&self, other: &Self) -> bool {
        self.nodes == other.nodes
    }
}

impl SceneDocument {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn node(&self, id: u32) -> Option<&SceneNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    pub fn node_mut(&mut self, id: u32) -> Option<&mut SceneNode> {
        self.nodes.iter_mut().find(|n| n.id == id)
    }

    fn mint_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    /// Validate a would-be parent link for `node_id` (`u32::MAX` = new
    /// node not yet in the document): parent must exist, differ from the
    /// node, and not be a descendant of the node.
    fn validate_parent(&self, node_id: u32, parent: Option<u32>) -> Result<(), EditorError> {
        let Some(parent_id) = parent else {
            return Ok(());
        };
        if self.node(parent_id).is_none() {
            return Err(EditorError::InvalidParent(parent_id));
        }
        if parent_id == node_id {
            return Err(EditorError::Cycle);
        }
        // Cycle iff node_id is an ancestor of the new parent.
        let mut cur = Some(parent_id);
        let mut guard = 0usize;
        while let Some(id) = cur {
            if id == node_id {
                return Err(EditorError::Cycle);
            }
            guard += 1;
            if guard > self.nodes.len() + 1 {
                break;
            }
            cur = self.node(id).and_then(|n| n.parent);
        }
        Ok(())
    }

    /// Append a fresh node under `parent` (None = root); returns its id.
    pub fn add_node(
        &mut self,
        parent: Option<u32>,
        name: impl Into<String>,
    ) -> Result<u32, EditorError> {
        self.validate_parent(u32::MAX, parent)?;
        let id = self.mint_id();
        let mut node = SceneNode::new(id, name);
        node.parent = parent;
        self.nodes.push(node);
        Ok(id)
    }

    pub fn children_of(&self, id: u32) -> Vec<u32> {
        self.nodes
            .iter()
            .filter(|n| n.parent == Some(id))
            .map(|n| n.id)
            .collect()
    }

    /// Root ids in document order (orphans with dangling parents count
    /// as roots for display purposes).
    pub fn roots(&self) -> Vec<u32> {
        self.nodes
            .iter()
            .filter(|n| n.parent.is_none_or(|p| self.node(p).is_none()))
            .map(|n| n.id)
            .collect()
    }

    /// Ancestor ids from the root down to (excluding) `id` itself.
    pub fn ancestors(&self, id: u32) -> Vec<u32> {
        let mut chain = Vec::new();
        let mut cur = self.node(id).and_then(|n| n.parent);
        let mut guard = 0usize;
        while let Some(parent_id) = cur {
            chain.push(parent_id);
            guard += 1;
            if guard > self.nodes.len() + 1 {
                break;
            }
            cur = self.node(parent_id).and_then(|n| n.parent);
        }
        chain.reverse();
        chain
    }

    /// True when `node` is `ancestor` itself or lives in its subtree.
    pub fn is_in_subtree(&self, node: u32, ancestor: u32) -> bool {
        if node == ancestor {
            return true;
        }
        self.ancestors(node).contains(&ancestor)
    }

    /// All ids in `root`'s subtree (including `root`), document order.
    pub fn subtree_ids(&self, root: u32) -> Vec<u32> {
        self.nodes
            .iter()
            .filter(|n| self.is_in_subtree(n.id, root))
            .map(|n| n.id)
            .collect()
    }

    /// Depth-first display order (roots first, children in doc order).
    pub fn display_order(&self) -> Vec<u32> {
        fn walk(doc: &SceneDocument, id: u32, out: &mut Vec<u32>, seen: &mut Vec<u32>) {
            if seen.contains(&id) {
                return;
            }
            seen.push(id);
            out.push(id);
            for child in doc.children_of(id) {
                walk(doc, child, out, seen);
            }
        }
        let mut out = Vec::new();
        let mut seen = Vec::new();
        for root in self.roots() {
            walk(self, root, &mut out, &mut seen);
        }
        out
    }

    /// Case-insensitive name search; ids in document order.
    pub fn search(&self, query: &str) -> Vec<u32> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return Vec::new();
        }
        self.nodes
            .iter()
            .filter(|n| n.name.to_lowercase().contains(&needle))
            .map(|n| n.id)
            .collect()
    }

    /// Aggregate document statistics (for the editor status bar).
    pub fn stats(&self) -> DocumentStats {
        let mut stats = DocumentStats {
            nodes: self.nodes.len(),
            roots: self.roots().len(),
            max_depth: 0,
            ..DocumentStats::default()
        };
        for node in &self.nodes {
            let depth = self.ancestors(node.id).len();
            stats.max_depth = stats.max_depth.max(depth);
            if node.parent.is_some_and(|p| self.node(p).is_none()) {
                stats.orphans += 1;
            }
            if !node.visible {
                stats.hidden += 1;
            }
        }
        stats
    }

    /// Inspector data for one node: breadcrumb path, depth, child count.
    pub fn inspect(&self, id: u32) -> Option<NodeInfo> {
        let node = self.node(id)?;
        let ancestors = self.ancestors(id);
        let mut path_names: Vec<&str> = ancestors
            .iter()
            .filter_map(|a| self.node(*a))
            .map(|n| n.name.as_str())
            .collect();
        path_names.push(node.name.as_str());
        Some(NodeInfo {
            id,
            name: node.name.clone(),
            path: path_names.join("/"),
            depth: ancestors.len(),
            parent: node.parent,
            child_count: self.children_of(id).len(),
            translation: node.translation,
            rotation: node.rotation,
            scale: node.scale,
            visible: node.visible,
        })
    }

    /// Materialize into an ECS world: one entity per node with `Name`
    /// and local `Transform`, hierarchy attached, world transforms
    /// propagated. Returns (node id, entity) pairs in document order.
    /// Visibility has no builtin component and is document-only state;
    /// games map it to their own component if needed.
    pub fn apply_to_world(&self, world: &mut World) -> Vec<(u32, Entity)> {
        let mut map: HashMap<u32, Entity> = HashMap::new();
        let mut pairs = Vec::with_capacity(self.nodes.len());
        for node in &self.nodes {
            let entity = world.spawn();
            world.insert(entity, Name(node.name.clone()));
            world.insert(entity, BuiltinTransform(node.transform()));
            map.insert(node.id, entity);
            pairs.push((node.id, entity));
        }
        for node in &self.nodes {
            if let Some(parent_id) = node.parent {
                if let (Some(&parent_entity), Some(&child_entity)) =
                    (map.get(&parent_id), map.get(&node.id))
                {
                    let _ = attach(world, parent_entity, child_entity);
                }
            }
        }
        propagate_world_transforms(world);
        pairs
    }

    /// Capture a document from a world: named/transformed entities in
    /// depth-first hierarchy order. Entities without a hierarchy link
    /// become roots. Visibility always captures as `true` (no builtin
    /// component stores it).
    pub fn capture_from_world(world: &World) -> Self {
        let entities = world.entities();
        let mut id_of: HashMap<Entity, u32> = HashMap::new();
        let mut doc = SceneDocument::new();
        let mut order: Vec<Entity> = Vec::new();
        // Iterative depth-first walk: hierarchy depth is data-driven and
        // recursion would overflow the stack on a long chain.
        fn walk(
            world: &World,
            root: Entity,
            order: &mut Vec<Entity>,
            seen: &mut std::collections::HashSet<Entity>,
        ) {
            let mut stack = vec![root];
            while let Some(entity) = stack.pop() {
                if !seen.insert(entity) {
                    continue;
                }
                order.push(entity);
                let children: Vec<Entity> = scene_children_of(world, entity)
                    .into_iter()
                    .filter(|c| world.is_alive(*c))
                    .collect();
                // Reverse so children keep their declaration order.
                stack.extend(children.into_iter().rev());
            }
        }
        let mut seen_set: std::collections::HashSet<Entity> = std::collections::HashSet::new();
        for &entity in &entities {
            if parent_of(world, entity).is_none() {
                walk(world, entity, &mut order, &mut seen_set);
            }
        }
        for &entity in &entities {
            if !seen_set.contains(&entity) {
                walk(world, entity, &mut order, &mut seen_set);
            }
        }
        for &entity in &order {
            let id = doc.mint_id();
            id_of.insert(entity, id);
        }
        for &entity in &order {
            let id = id_of[&entity];
            let name = world
                .get::<Name>(entity)
                .map(|n| n.0.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("entity_{}", entity.id));
            let local = world
                .get::<BuiltinTransform>(entity)
                .map(|t| t.0)
                .unwrap_or(MathTransform::IDENTITY);
            let parent = parent_of(world, entity)
                .filter(|p| world.is_alive(*p))
                .and_then(|p| id_of.get(&p).copied());
            doc.nodes.push(SceneNode {
                id,
                name,
                parent,
                translation: local.translation,
                rotation: local.rotation,
                scale: local.scale,
                visible: true,
            });
        }
        doc
    }

    /// Serialize to the line-based `ferrum-scene 1` text format.
    /// Names must not contain whitespace — spaces are written as `_`
    /// (lossy); validate user input in the shell before committing.
    pub fn to_text(&self) -> String {
        let mut out = String::from("ferrum-scene 1\n");
        for n in &self.nodes {
            let parent = n
                .parent
                .map(|p| p.to_string())
                .unwrap_or_else(|| "-".into());
            let clean_name: String = n
                .name
                .chars()
                .map(|c| if c.is_whitespace() { '_' } else { c })
                .collect();
            out.push_str(&format!(
                "node id={} parent={} name={} t={},{},{} r={},{},{},{} s={},{},{} vis={}\n",
                n.id,
                parent,
                clean_name,
                n.translation.x,
                n.translation.y,
                n.translation.z,
                n.rotation.x,
                n.rotation.y,
                n.rotation.z,
                n.rotation.w,
                n.scale.x,
                n.scale.y,
                n.scale.z,
                u8::from(n.visible),
            ));
        }
        out
    }

    /// Parse the `ferrum-scene 1` text format (see [`SceneDocument::to_text`]).
    /// Parent ids must reference earlier ids (as produced by `to_text`
    /// and by capture), which keeps the graph acyclic by construction.
    pub fn from_text(text: &str) -> Result<Self, EditorError> {
        let parse_err = |m: String| EditorError::Parse(m);
        let mut lines = text.lines();
        match lines.next() {
            Some(header) if header.trim() == "ferrum-scene 1" => {}
            other => {
                return Err(parse_err(format!(
                    "expected 'ferrum-scene 1' header, got {other:?}"
                )));
            }
        }
        let mut doc = SceneDocument::new();
        for (lineno, raw) in text.lines().enumerate().skip(1) {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut fields: HashMap<&str, &str> = HashMap::new();
            for token in line.split_whitespace().skip(1) {
                if let Some((k, v)) = token.split_once('=') {
                    fields.insert(k, v);
                }
            }
            let get = |k: &str| -> Result<&str, EditorError> {
                fields
                    .get(k)
                    .copied()
                    .ok_or_else(|| parse_err(format!("line {}: missing {k}=", lineno + 1)))
            };
            let parse = <f32 as std::str::FromStr>::from_str;
            let id: u32 = get("id")?
                .parse()
                .map_err(|_| parse_err(format!("line {}: bad id", lineno + 1)))?;
            if doc.node(id).is_some() {
                return Err(parse_err(format!("line {}: duplicate id {id}", lineno + 1)));
            }
            let parent_raw = get("parent")?;
            let parent = if parent_raw == "-" {
                None
            } else {
                let p: u32 = parent_raw
                    .parse()
                    .map_err(|_| parse_err(format!("line {}: bad parent", lineno + 1)))?;
                if doc.node(p).is_none() {
                    return Err(parse_err(format!(
                        "line {}: parent {p} not yet defined",
                        lineno + 1
                    )));
                }
                Some(p)
            };
            let nums = |k: &str, count: usize| -> Result<Vec<f32>, EditorError> {
                let raw = get(k)?;
                let parts: Vec<f32> = raw
                    .split(',')
                    .map(parse)
                    .collect::<Result<_, _>>()
                    .map_err(|_| parse_err(format!("line {}: bad numbers in {k}=", lineno + 1)))?;
                if parts.len() != count {
                    return Err(parse_err(format!(
                        "line {}: {k}= needs {count} numbers",
                        lineno + 1
                    )));
                }
                Ok(parts)
            };
            let t = nums("t", 3)?;
            let r = nums("r", 4)?;
            let s = nums("s", 3)?;
            let vis: u8 = get("vis")?
                .parse()
                .map_err(|_| parse_err(format!("line {}: bad vis", lineno + 1)))?;
            let node = SceneNode {
                id,
                name: get("name")?.to_string(),
                parent,
                translation: Vec3::new(t[0], t[1], t[2]),
                rotation: Quat::from_xyzw(r[0], r[1], r[2], r[3]),
                scale: Vec3::new(s[0], s[1], s[2]),
                visible: vis != 0,
            };
            // u32::MAX would overflow (panic in debug, wrap in release).
            doc.next_id = doc.next_id.max(id.saturating_add(1));
            doc.nodes.push(node);
        }
        Ok(doc)
    }
}

/// Aggregate document statistics (see [`SceneDocument::stats`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DocumentStats {
    pub nodes: usize,
    pub roots: usize,
    pub max_depth: usize,
    /// Nodes whose parent id does not resolve.
    pub orphans: usize,
    pub hidden: usize,
}

/// Inspector view of one node (see [`SceneDocument::inspect`]).
#[derive(Debug, Clone, PartialEq)]
pub struct NodeInfo {
    pub id: u32,
    pub name: String,
    /// Breadcrumb `Root/Child/.../Self`.
    pub path: String,
    pub depth: usize,
    pub parent: Option<u32>,
    pub child_count: usize,
    pub translation: Vec3,
    pub rotation: Quat,
    pub scale: Vec3,
    pub visible: bool,
}

// ---------------------------------------------------------------------------
// Commands + session (selection, undo/redo, dirty tracking, play mode)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Command {
    AddNode(SceneNode),
    RemoveNode(SceneNode),
    AddSubtree(Vec<SceneNode>),
    RemoveSubtree(Vec<SceneNode>),
    Rename {
        id: u32,
        name: String,
    },
    SetTransform {
        id: u32,
        translation: Vec3,
        rotation: Quat,
        scale: Vec3,
    },
    SetParent {
        id: u32,
        parent: Option<u32>,
    },
    SetVisible {
        id: u32,
        visible: bool,
    },
    /// Reorder a node within the document (sibling order / draw order).
    MoveNode {
        id: u32,
        to: usize,
    },
}

#[derive(Debug)]
struct HistoryEntry {
    forward: Command,
    inverse: Command,
}

/// Editing session over a [`SceneDocument`]: every mutation goes
/// through a command with an inverse, giving undo/redo. Direct
/// `document` edits bypass history — use [`EditorSession::load_document`]
/// to replace the whole document (history cleared).
#[derive(Debug, Default)]
pub struct EditorSession {
    document: SceneDocument,
    selection: Vec<u32>,
    undo_stack: Vec<HistoryEntry>,
    redo_stack: Vec<HistoryEntry>,
    saved: SceneDocument,
    play_snapshot: Option<SceneDocument>,
}

impl EditorSession {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn document(&self) -> &SceneDocument {
        &self.document
    }

    /// Replace the document wholesale (e.g. after `from_text`):
    /// history and selection cleared, document becomes the saved state.
    pub fn load_document(&mut self, document: SceneDocument) {
        self.document = document.clone();
        self.saved = document;
        self.selection.clear();
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.play_snapshot = None;
    }

    pub fn selection(&self) -> &[u32] {
        &self.selection
    }

    pub fn select(&mut self, id: Option<u32>) {
        self.selection = match id {
            Some(id) if self.document.node(id).is_some() => vec![id],
            Some(_) | None => Vec::new(),
        };
    }

    pub fn select_many(&mut self, ids: &[u32]) {
        self.selection = ids
            .iter()
            .copied()
            .filter(|id| self.document.node(*id).is_some())
            .collect();
    }

    pub fn clear_selection(&mut self) {
        self.selection.clear();
    }

    fn prune_selection(&mut self) {
        self.selection
            .retain(|id| self.document.node(*id).is_some());
    }

    /// True when the document differs from the last saved state.
    pub fn is_dirty(&self) -> bool {
        self.document != self.saved
    }

    pub fn mark_saved(&mut self) {
        self.saved = self.document.clone();
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    fn apply(&mut self, command: &Command) -> bool {
        match command {
            Command::AddNode(node) => {
                if self.document.node(node.id).is_some() {
                    return false;
                }
                self.document.next_id = self.document.next_id.max(node.id.saturating_add(1));
                self.document.nodes.push(node.clone());
                true
            }
            Command::RemoveNode(node) => {
                let Some(pos) = self.document.nodes.iter().position(|n| n.id == node.id) else {
                    return false;
                };
                self.document.nodes.remove(pos);
                true
            }
            Command::AddSubtree(nodes) => {
                if nodes.iter().any(|n| self.document.node(n.id).is_some()) {
                    return false;
                }
                for node in nodes {
                    self.document.next_id = self.document.next_id.max(node.id.saturating_add(1));
                    self.document.nodes.push(node.clone());
                }
                true
            }
            Command::RemoveSubtree(nodes) => {
                let ids: Vec<u32> = nodes.iter().map(|n| n.id).collect();
                if ids.iter().any(|id| self.document.node(*id).is_none()) {
                    return false;
                }
                self.document.nodes.retain(|n| !ids.contains(&n.id));
                true
            }
            Command::Rename { id, name } => match self.document.node_mut(*id) {
                Some(node) => {
                    node.name = name.clone();
                    true
                }
                None => false,
            },
            Command::SetTransform {
                id,
                translation,
                rotation,
                scale,
            } => match self.document.node_mut(*id) {
                Some(node) => {
                    node.translation = *translation;
                    node.rotation = *rotation;
                    node.scale = *scale;
                    true
                }
                None => false,
            },
            Command::SetParent { id, parent } => {
                if self.document.validate_parent(*id, *parent).is_err() {
                    return false;
                }
                match self.document.node_mut(*id) {
                    Some(node) => {
                        node.parent = *parent;
                        true
                    }
                    None => false,
                }
            }
            Command::SetVisible { id, visible } => match self.document.node_mut(*id) {
                Some(node) => {
                    node.visible = *visible;
                    true
                }
                None => false,
            },
            Command::MoveNode { id, to } => {
                let Some(from) = self.document.nodes.iter().position(|n| n.id == *id) else {
                    return false;
                };
                let to = (*to).min(self.document.nodes.len().saturating_sub(1));
                if from == to {
                    return false;
                }
                let node = self.document.nodes.remove(from);
                self.document.nodes.insert(to, node);
                true
            }
        }
    }

    /// Compute the inverse of `command` against current state, apply
    /// it, and record history. Returns false (no state change) when the
    /// command is not applicable (unknown node, cycle, …).
    fn execute(&mut self, command: Command) -> bool {
        let inverse = match &command {
            Command::AddNode(node) => Command::RemoveNode(node.clone()),
            Command::RemoveNode(node) => Command::AddNode(node.clone()),
            Command::AddSubtree(nodes) => Command::RemoveSubtree(nodes.clone()),
            Command::RemoveSubtree(nodes) => Command::AddSubtree(nodes.clone()),
            Command::Rename { id, name: _ } => {
                let Some(old) = self.document.node(*id).map(|n| n.name.clone()) else {
                    return false;
                };
                Command::Rename { id: *id, name: old }
            }
            Command::SetTransform { id, .. } => {
                let Some(old) = self.document.node(*id) else {
                    return false;
                };
                Command::SetTransform {
                    id: *id,
                    translation: old.translation,
                    rotation: old.rotation,
                    scale: old.scale,
                }
            }
            Command::SetParent { id, .. } => {
                let Some(old) = self.document.node(*id).map(|n| n.parent) else {
                    return false;
                };
                Command::SetParent {
                    id: *id,
                    parent: old,
                }
            }
            Command::SetVisible { id, .. } => {
                let Some(old) = self.document.node(*id).map(|n| n.visible) else {
                    return false;
                };
                Command::SetVisible {
                    id: *id,
                    visible: old,
                }
            }
            Command::MoveNode { id, .. } => {
                let Some(old) = self.document.nodes.iter().position(|n| n.id == *id) else {
                    return false;
                };
                Command::MoveNode { id: *id, to: old }
            }
        };
        if !self.apply(&command) {
            return false;
        }
        self.undo_stack.push(HistoryEntry {
            forward: command,
            inverse,
        });
        self.redo_stack.clear();
        self.prune_selection();
        true
    }

    pub fn undo(&mut self) -> bool {
        let Some(entry) = self.undo_stack.pop() else {
            return false;
        };
        let applied = self.apply(&entry.inverse);
        if applied {
            self.redo_stack.push(entry);
            self.prune_selection();
        }
        applied
    }

    pub fn redo(&mut self) -> bool {
        let Some(entry) = self.redo_stack.pop() else {
            return false;
        };
        let applied = self.apply(&entry.forward);
        if applied {
            self.undo_stack.push(entry);
            self.prune_selection();
        }
        applied
    }

    /// Add a node (records history); returns its id.
    pub fn add_node(&mut self, parent: Option<u32>, name: impl Into<String>) -> Option<u32> {
        if self.document.validate_parent(u32::MAX, parent).is_err() {
            return None;
        }
        let id = self.document.mint_id();
        let mut node = SceneNode::new(id, name);
        node.parent = parent;
        if self.execute(Command::AddNode(node)) {
            Some(id)
        } else {
            None
        }
    }

    /// Remove a single leaf node (non-leaf removal: use
    /// [`EditorSession::remove_subtree`]).
    pub fn remove_node(&mut self, id: u32) -> bool {
        if !self.document.children_of(id).is_empty() {
            return false;
        }
        match self.document.node(id).cloned() {
            Some(node) => self.execute(Command::RemoveNode(node)),
            None => false,
        }
    }

    /// Remove a node and its whole subtree as one undoable command.
    pub fn remove_subtree(&mut self, id: u32) -> bool {
        let ids = self.document.subtree_ids(id);
        if ids.is_empty() {
            return false;
        }
        let nodes: Vec<SceneNode> = ids
            .iter()
            .filter_map(|nid| self.document.node(*nid).cloned())
            .collect();
        self.execute(Command::RemoveSubtree(nodes))
    }

    /// Duplicate a subtree with fresh ids; the copy's root keeps the
    /// original root's name + " copy" and the same parent. Returns the
    /// new root id (and selects it).
    pub fn duplicate_subtree(&mut self, id: u32) -> Option<u32> {
        let source_ids = self.document.subtree_ids(id);
        if source_ids.is_empty() {
            return None;
        }
        let mut id_map: HashMap<u32, u32> = HashMap::new();
        let mut copies: Vec<SceneNode> = Vec::with_capacity(source_ids.len());
        for old_id in &source_ids {
            id_map.insert(*old_id, self.document.mint_id());
        }
        let mut new_root = u32::MAX;
        for old_id in &source_ids {
            let Some(old) = self.document.node(*old_id) else {
                continue;
            };
            let new_id = id_map[old_id];
            if *old_id == id {
                new_root = new_id;
            }
            let mut copy = old.clone();
            copy.id = new_id;
            copy.parent = old
                .parent
                .and_then(|p| id_map.get(&p).copied())
                .or(old.parent.filter(|p| !source_ids.contains(p)));
            if *old_id == id {
                copy.name = format!("{} copy", old.name);
            }
            copies.push(copy);
        }
        if self.execute(Command::AddSubtree(copies)) {
            self.select(Some(new_root));
            Some(new_root)
        } else {
            None
        }
    }

    pub fn rename(&mut self, id: u32, name: impl Into<String>) -> bool {
        self.execute(Command::Rename {
            id,
            name: name.into(),
        })
    }

    pub fn set_transform(
        &mut self,
        id: u32,
        translation: Vec3,
        rotation: Quat,
        scale: Vec3,
    ) -> bool {
        self.execute(Command::SetTransform {
            id,
            translation,
            rotation,
            scale,
        })
    }

    /// Reparent (None = root). Rejects unknown nodes and cycles.
    pub fn set_parent(&mut self, id: u32, parent: Option<u32>) -> bool {
        self.execute(Command::SetParent { id, parent })
    }

    pub fn set_visible(&mut self, id: u32, visible: bool) -> bool {
        self.execute(Command::SetVisible { id, visible })
    }

    /// Reorder a node in document order (undoable). Clamped to the last
    /// position; a no-op move returns false.
    pub fn move_node(&mut self, id: u32, to: usize) -> bool {
        self.execute(Command::MoveNode { id, to })
    }

    /// Enter play mode: snapshot the document so play-time edits can be
    /// discarded on exit. False when already playing.
    pub fn enter_play(&mut self) -> bool {
        if self.play_snapshot.is_some() {
            return false;
        }
        self.play_snapshot = Some(self.document.clone());
        true
    }

    pub fn is_playing(&self) -> bool {
        self.play_snapshot.is_some()
    }

    /// Leave play mode; with `restore = true` the pre-play document is
    /// put back (play edits discarded), otherwise edits are kept.
    pub fn exit_play(&mut self, restore: bool) -> bool {
        let Some(snapshot) = self.play_snapshot.take() else {
            return false;
        };
        if restore {
            self.document = snapshot;
            self.prune_selection();
        }
        true
    }
}

// ---------------------------------------------------------------------------
// Viewport picking
// ---------------------------------------------------------------------------

/// Ray–sphere intersection distance `t` (origin + dir·t), `dir`
/// normalized internally. `None` on miss or degenerate ray.
pub fn ray_sphere(origin: Vec3, direction: Vec3, center: Vec3, radius: f32) -> Option<f32> {
    let dir = direction.normalize();
    if dir == Vec3::ZERO {
        return None;
    }
    let oc = origin - center;
    let b = oc.dot(dir);
    let c = oc.length_squared() - radius * radius;
    let disc = b * b - c;
    if disc < 0.0 {
        return None;
    }
    let t = -b - disc.sqrt();
    if t < 0.0 {
        // Origin inside the sphere: count as a hit at distance 0.
        if c <= 0.0 {
            return Some(0.0);
        }
        return None;
    }
    Some(t)
}

/// Pick the nearest document node whose sphere (position + radius from
/// the caller, e.g. [`pick_in_world`]) is hit by the ray.
pub fn pick_in_document(
    document: &SceneDocument,
    spheres: &[(u32, Vec3, f32)],
    origin: Vec3,
    direction: Vec3,
) -> Option<u32> {
    let mut best: Option<(f32, u32)> = None;
    for &(id, center, radius) in spheres {
        if document.node(id).is_none() {
            continue;
        }
        if let Some(t) = ray_sphere(origin, direction, center, radius) {
            if best.is_none_or(|(bt, _)| t < bt) {
                best = Some((t, id));
            }
        }
    }
    best.map(|(_, id)| id)
}

/// Pick the nearest ECS entity with a `Transform` along the ray.
/// Sphere radius per entity is its max scale component (unit-sphere
/// convention). World transforms are propagated first.
pub fn pick_in_world(world: &mut World, origin: Vec3, direction: Vec3) -> Option<Entity> {
    propagate_world_transforms(world);
    let mut best: Option<(f32, Entity)> = None;
    for entity in world.entities() {
        let Some(local) = world.get::<BuiltinTransform>(entity) else {
            continue;
        };
        let center = world_transform_of(world, entity)
            .map(|w| w.translation)
            .unwrap_or(local.0.translation);
        let radius = local
            .0
            .scale
            .x
            .abs()
            .max(local.0.scale.y.abs())
            .max(local.0.scale.z.abs());
        if let Some(t) = ray_sphere(origin, direction, center, radius.max(1e-4)) {
            if best.is_none_or(|(bt, _)| t < bt) {
                best = Some((t, entity));
            }
        }
    }
    best.map(|(_, e)| e)
}

/// Screen NDC (−1..1) → world ray, given the inverse view-projection.
/// Returns (origin at near plane, normalized direction).
pub fn ray_from_ndc(ndc: (f32, f32), inverse_view_proj: Mat4) -> (Vec3, Vec3) {
    let near_h = inverse_view_proj * Vec4::new(ndc.0, ndc.1, -1.0, 1.0);
    let near = near_h.truncate() / near_h.w;
    // Far-plane homogeneous points land at w == 0 under perspective
    // (a point at infinity = the ray direction itself), so divide
    // only when w is safely non-zero and otherwise use xyz directly.
    let far_h = inverse_view_proj * Vec4::new(ndc.0, ndc.1, 1.0, 1.0);
    let far_point = if far_h.w.abs() > 1e-6 {
        far_h.truncate() / far_h.w
    } else {
        far_h.truncate()
    };
    let dir = (far_point - near).normalize();
    (near, dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ferrum_math::Transform as MathTransform;

    #[test]
    fn session_add_rename_undo_redo() {
        let mut session = EditorSession::new();
        assert!(!session.is_dirty());
        let root = session.add_node(None, "Root").unwrap();
        let child = session.add_node(Some(root), "Child").unwrap();
        assert!(session.is_dirty());
        session.mark_saved();
        assert!(!session.is_dirty());

        assert!(session.rename(child, "Hero"));
        assert_eq!(session.document().node(child).unwrap().name, "Hero");
        assert!(session.is_dirty());
        assert!(session.undo());
        assert_eq!(session.document().node(child).unwrap().name, "Child");
        assert!(!session.is_dirty(), "undo back to saved state is clean");
        assert!(session.redo());
        assert_eq!(session.document().node(child).unwrap().name, "Hero");

        assert!(session.undo());
        assert!(session.undo());
        assert!(session.undo());
        assert_eq!(session.document().len(), 0);
        assert!(!session.undo());
        assert!(session.redo());
        assert_eq!(session.document().len(), 1);
    }

    #[test]
    fn reparent_rejects_cycles_and_unknown_parents() {
        let mut session = EditorSession::new();
        let a = session.add_node(None, "A").unwrap();
        let b = session.add_node(Some(a), "B").unwrap();
        let c = session.add_node(Some(b), "C").unwrap();
        assert!(
            !session.set_parent(a, Some(c)),
            "a under descendant c is a cycle"
        );
        assert!(!session.set_parent(a, Some(a)));
        assert!(!session.set_parent(b, Some(999)));
        assert!(!session.set_parent(999, None));
        assert!(session.set_parent(c, Some(a)));
        assert_eq!(session.document().node(c).unwrap().parent, Some(a));
        assert!(session.undo());
        assert_eq!(session.document().node(c).unwrap().parent, Some(b));
    }

    #[test]
    fn move_node_reorders_and_is_undoable() {
        let mut session = EditorSession::new();
        let a = session.add_node(None, "A").unwrap();
        let b = session.add_node(None, "B").unwrap();
        let c = session.add_node(None, "C").unwrap();
        let order = |s: &EditorSession| s.document().nodes.iter().map(|n| n.id).collect::<Vec<_>>();
        assert_eq!(order(&session), vec![a, b, c]);
        assert!(session.move_node(c, 0));
        assert_eq!(order(&session), vec![c, a, b]);
        // Clamped to the last position.
        assert!(session.move_node(c, 99));
        assert_eq!(order(&session), vec![a, b, c]);
        // A no-op move is rejected and adds no history entry.
        assert!(!session.move_node(b, 1));
        assert!(session.undo());
        assert!(session.undo());
        assert_eq!(order(&session), vec![a, b, c]);
        assert!(!session.move_node(999, 0));
    }

    #[test]
    fn search_matches_names_case_insensitively() {
        let mut session = EditorSession::new();
        let root = session.add_node(None, "World").unwrap();
        let hero = session.add_node(Some(root), "Hero").unwrap();
        let _crate = session.add_node(Some(root), "Crate").unwrap();
        assert_eq!(session.document().search("hero"), vec![hero]);
        assert_eq!(session.document().search("R"), vec![root, hero, _crate]);
        assert!(session.document().search("").is_empty());
        assert!(session.document().search("missing").is_empty());
    }

    #[test]
    fn document_stats_summarize_the_tree() {
        let mut session = EditorSession::new();
        let root = session.add_node(None, "Root").unwrap();
        let child = session.add_node(Some(root), "Child").unwrap();
        let _grand = session.add_node(Some(child), "Grand").unwrap();
        session.set_visible(child, false);
        let stats = session.document().stats();
        assert_eq!(stats.nodes, 3);
        assert_eq!(stats.roots, 1);
        assert_eq!(stats.max_depth, 2);
        assert_eq!(stats.hidden, 1);
        assert_eq!(stats.orphans, 0);
    }

    #[test]
    fn remove_leaf_and_subtree_with_undo() {
        let mut session = EditorSession::new();
        let root = session.add_node(None, "Root").unwrap();
        let b = session.add_node(Some(root), "B").unwrap();
        let _c = session.add_node(Some(root), "C").unwrap();
        let d = session.add_node(Some(b), "D").unwrap();
        // display order: Root, B, D, C (depth-first)
        assert_eq!(session.document().display_order(), vec![root, b, d, _c]);
        assert!(!session.remove_node(root), "non-leaf cannot single-remove");
        assert!(session.remove_node(d));
        assert!(session.document().node(d).is_none());
        assert!(session.undo());
        assert!(session.document().node(d).is_some());

        assert!(session.remove_subtree(b));
        assert!(session.document().node(b).is_none());
        assert!(session.document().node(d).is_none());
        assert!(session.document().node(_c).is_some());
        assert!(session.undo());
        assert_eq!(session.document().len(), 4);
    }

    #[test]
    fn duplicate_subtree_remaps_ids_and_keeps_parent() {
        let mut session = EditorSession::new();
        let root = session.add_node(None, "Root").unwrap();
        let child = session.add_node(Some(root), "Child").unwrap();
        let copy_root = session.duplicate_subtree(root).unwrap();
        assert_ne!(copy_root, root);
        assert_eq!(session.document().len(), 4);
        let copy = session.document().node(copy_root).unwrap();
        assert_eq!(copy.name, "Root copy");
        assert_eq!(copy.parent, None);
        let copies_children = session.document().children_of(copy_root);
        assert_eq!(copies_children.len(), 1);
        assert_ne!(copies_children[0], child);
        assert_eq!(
            session.document().node(copies_children[0]).unwrap().name,
            "Child"
        );
        assert_eq!(session.selection(), [copy_root].as_slice());
    }

    #[test]
    fn inspect_path_depth_and_dirty_play_cycle() {
        let mut session = EditorSession::new();
        let a = session.add_node(None, "World").unwrap();
        let b = session.add_node(Some(a), "Level").unwrap();
        let c = session.add_node(Some(b), "Hero").unwrap();
        let info = session.document().inspect(c).unwrap();
        assert_eq!(info.path, "World/Level/Hero");
        assert_eq!(info.depth, 2);
        assert_eq!(info.child_count, 0);
        assert_eq!(session.document().inspect(a).unwrap().child_count, 1);

        session.mark_saved();
        assert!(session.enter_play());
        assert!(!session.enter_play(), "already playing");
        assert!(session.rename(c, "EditedInPlay"));
        assert!(session.is_dirty());
        assert!(session.exit_play(true));
        assert_eq!(session.document().node(c).unwrap().name, "Hero");
        assert!(!session.is_dirty());
        assert!(!session.exit_play(true), "not playing anymore");
    }

    #[test]
    fn text_roundtrip_and_parse_validation() {
        let mut doc = SceneDocument::new();
        let a = doc.add_node(None, "Root").unwrap();
        let b = doc.add_node(Some(a), "Hero_One").unwrap();
        doc.node_mut(b).unwrap().translation = Vec3::new(1.0, 2.0, 3.0);
        let text = doc.to_text();
        let parsed = SceneDocument::from_text(&text).unwrap();
        assert_eq!(parsed, doc);
        assert_eq!(
            parsed.node(b).unwrap().translation,
            Vec3::new(1.0, 2.0, 3.0)
        );

        assert!(SceneDocument::from_text("nope\n").is_err());
        let dangling =
            "ferrum-scene 1\nnode id=2 parent=9 name=X t=0,0,0 r=0,0,0,1 s=1,1,1 vis=1\n";
        assert!(SceneDocument::from_text(dangling).is_err());
        let dup = "ferrum-scene 1\nnode id=1 parent=- name=X t=0,0,0 r=0,0,0,1 s=1,1,1 vis=1\nnode id=1 parent=- name=Y t=0,0,0 r=0,0,0,1 s=1,1,1 vis=1\n";
        assert!(SceneDocument::from_text(dup).is_err());
    }

    #[test]
    fn apply_to_world_and_capture_roundtrip() {
        let mut doc = SceneDocument::new();
        let root = doc.add_node(None, "Root").unwrap();
        let child = doc.add_node(Some(root), "Child").unwrap();
        doc.node_mut(root).unwrap().translation = Vec3::new(1.0, 0.0, 0.0);
        doc.node_mut(child).unwrap().translation = Vec3::new(0.0, 2.0, 0.0);

        let mut world = World::new();
        let pairs = doc.apply_to_world(&mut world);
        let child_entity = pairs.iter().find(|(id, _)| *id == child).unwrap().1;
        let child_world = world_transform_of(&world, child_entity).unwrap();
        assert_eq!(child_world.translation, Vec3::new(1.0, 2.0, 0.0));

        let captured = SceneDocument::capture_from_world(&world);
        assert_eq!(captured.len(), 2);
        let cap_child = captured.nodes.iter().find(|n| n.name == "Child").unwrap();
        let cap_root = captured.nodes.iter().find(|n| n.name == "Root").unwrap();
        assert_eq!(cap_child.parent, Some(cap_root.id));
        assert_eq!(cap_child.translation, Vec3::new(0.0, 2.0, 0.0));
        assert_eq!(captured.inspect(cap_child.id).unwrap().path, "Root/Child");
    }

    #[test]
    fn picking_nearest_sphere_and_world_entity() {
        let mut doc = SceneDocument::new();
        let near = doc.add_node(None, "Near").unwrap();
        let far = doc.add_node(None, "Far").unwrap();
        let spheres = vec![
            (near, Vec3::new(0.0, 0.0, -3.0), 1.0),
            (far, Vec3::new(0.0, 0.0, -10.0), 2.0),
        ];
        assert_eq!(
            pick_in_document(&doc, &spheres, Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0)),
            Some(near)
        );
        assert_eq!(
            pick_in_document(&doc, &spheres, Vec3::ZERO, Vec3::new(0.0, 0.0, 1.0)),
            None
        );
        assert_eq!(
            ray_sphere(Vec3::ZERO, Vec3::Z, Vec3::new(0.0, 0.0, 5.0), 1.0),
            Some(4.0)
        );

        let mut world = World::new();
        let ball = world.spawn();
        let _other = world.spawn();
        world.insert(
            ball,
            BuiltinTransform(MathTransform::from_translation(Vec3::X)),
        );
        world.insert(
            _other,
            BuiltinTransform(MathTransform::from_translation(Vec3::new(2.0, 0.0, 0.0))),
        );
        assert_eq!(pick_in_world(&mut world, Vec3::ZERO, Vec3::X), Some(ball));
        let (_origin, dir) = ray_from_ndc(
            (0.0, 0.0),
            Mat4::perspective_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1, 100.0).inverse(),
        );
        assert!(dir.z < -0.99, "centre ray goes forward -Z: {dir:?}");
    }
}
