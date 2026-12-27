//! Faithful Rust port of the canonical StonyPerms engine (`engine/engine.go`).
//!
//! Sections 3-7 of `spec/SPEC.md` are implemented here:
//!
//! | SPEC | Entry point |
//! | :--- | :--- |
//! | 3. Context matching | [`crate::local::model::matches_context`] |
//! | 4. Node pattern matching | [`evaluate_node_match`] |
//! | 5. Single-entity node selection | [`select_best_node`] |
//! | 6.1 Inheritance | [`LocalEngine::resolve_inherited_groups`], [`LocalEngine::resolve_group_hierarchy`] |
//! | 6.2 Evaluation | [`LocalEngine::evaluate_at`], [`LocalEngine::group_permission_value_at`] |
//! | 6.3 Primary group | [`LocalEngine::resolve_primary_group_at`] |
//! | 7. Affixes and metadata | [`LocalEngine::prefix_at`], [`LocalEngine::suffix_at`], [`LocalEngine::resolve_all_meta_at`] |
//!
//! Source labels are byte-identical to Gate's (`user:direct`, `group:vip`,
//! `group:vip:wildcard (kit.*)`, `default (undefined)`, `none (nil user)`).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Mutex, OnceLock};

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::local::model::{Affix, Group, MetaEntry, Node, User};
use crate::local::storage::{DEFAULT_GROUP, DataBundle, LocalStorage};
use crate::model::{GroupRef, MatchResult, Snapshot, Tri, UserInfo};
use crate::{Result, model};

/// Upper bound on the compiled regex cache, matching `maxCompiledRegexCache`.
pub const MAX_COMPILED_REGEX_CACHE: usize = 1024;

/// Returns the current Unix time in seconds.
#[must_use]
pub fn now_unix() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

/// How the effective primary group is derived (SPEC section 6.3).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PrimaryGroupMode {
    /// Use the stored `primaryGroup`, falling back to the default group.
    #[default]
    Stored,
    /// Highest-weight active direct parent, tie-breaking on lowercase name ascending.
    ParentsByWeight,
    /// First entry of the resolved inherited group list.
    AllParentsByWeight,
}

impl PrimaryGroupMode {
    /// Parses a configuration value, defaulting to [`PrimaryGroupMode::Stored`].
    #[must_use]
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "parents-by-weight" => Self::ParentsByWeight,
            "all-parents-by-weight" => Self::AllParentsByWeight,
            _ => Self::Stored,
        }
    }

    /// Returns the configuration spelling of this mode.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stored => "stored",
            Self::ParentsByWeight => "parents-by-weight",
            Self::AllParentsByWeight => "all-parents-by-weight",
        }
    }
}

/// Prefix/suffix stacking configuration (SPEC section 7.2).
///
/// Defaults match Gate's `engine.New()`: stacking disabled, deduplication enabled.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct StackConfig {
    /// Enable stacked prefix formatting.
    pub prefix_enabled: bool,
    /// Spacer before the first prefix.
    pub prefix_start_spacer: String,
    /// Spacer between prefixes.
    pub prefix_mid_spacer: String,
    /// Spacer after the last prefix.
    pub prefix_end_spacer: String,
    /// Enable stacked suffix formatting.
    pub suffix_enabled: bool,
    /// Spacer before the first suffix.
    pub suffix_start_spacer: String,
    /// Spacer between suffixes.
    pub suffix_mid_spacer: String,
    /// Spacer after the last suffix.
    pub suffix_end_spacer: String,
    /// Drop duplicate affix values, keeping the first collected occurrence.
    pub deduplicate: bool,
}

impl Default for StackConfig {
    fn default() -> Self {
        Self {
            prefix_enabled: false,
            prefix_start_spacer: String::new(),
            prefix_mid_spacer: " ".to_owned(),
            prefix_end_spacer: String::new(),
            suffix_enabled: false,
            suffix_start_spacer: String::new(),
            suffix_mid_spacer: " ".to_owned(),
            suffix_end_spacer: String::new(),
            deduplicate: true,
        }
    }
}

impl From<&crate::config::StackConfig> for StackConfig {
    fn from(config: &crate::config::StackConfig) -> Self {
        Self {
            prefix_enabled: config.prefix_enabled,
            prefix_start_spacer: config.prefix_start_spacer.clone(),
            prefix_mid_spacer: config.prefix_mid_spacer.clone(),
            prefix_end_spacer: config.prefix_end_spacer.clone(),
            suffix_enabled: config.suffix_enabled,
            suffix_start_spacer: config.suffix_start_spacer.clone(),
            suffix_mid_spacer: config.suffix_mid_spacer.clone(),
            suffix_end_spacer: config.suffix_end_spacer.clone(),
            deduplicate: config.deduplicate,
        }
    }
}

/// Engine-wide settings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EngineConfig {
    /// Primary group calculation mode.
    pub primary_group_calculation: PrimaryGroupMode,
    /// Prefix/suffix stacking settings.
    pub stack: StackConfig,
    /// Fallback group for synthetic users and empty `primaryGroup` values.
    pub default_group: String,
    /// Whether administrative mutations append entries to the audit log.
    pub audit_log_enabled: bool,
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            primary_group_calculation: PrimaryGroupMode::Stored,
            stack: StackConfig::default(),
            default_group: DEFAULT_GROUP.to_owned(),
            audit_log_enabled: true,
        }
    }
}

impl From<&crate::config::StandaloneConfig> for EngineConfig {
    fn from(config: &crate::config::StandaloneConfig) -> Self {
        let default_group = config.default_group.trim().to_ascii_lowercase();
        Self {
            primary_group_calculation: PrimaryGroupMode::parse(&config.primary_group_calculation),
            stack: StackConfig::from(&config.stack),
            default_group: if default_group.is_empty() {
                DEFAULT_GROUP.to_owned()
            } else {
                default_group
            },
            audit_log_enabled: config.audit_log_enabled,
        }
    }
}

/// Result of one permission evaluation, including Gate's diagnostic source label.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckResult {
    /// Tri-state result.
    pub value: Tri,
    /// Source label, for example `user:direct` or `group:vip:wildcard (kit.*)`.
    pub source: String,
    /// Matching node, when one was found.
    pub node: Option<Node>,
}

impl CheckResult {
    /// Returns true when the result is a concrete grant or denial.
    #[must_use]
    pub const fn defined(&self) -> bool {
        !matches!(self.value, Tri::Undefined)
    }

    fn undefined() -> Self {
        Self {
            value: Tri::Undefined,
            source: "default (undefined)".to_owned(),
            node: None,
        }
    }
}

/// Which affix list a group or user is scanned for.
#[derive(Clone, Copy, Debug)]
enum AffixKind {
    Prefix,
    Suffix,
}

/// Standalone engine over a loaded [`DataBundle`].
#[derive(Clone, Debug)]
pub struct LocalEngine {
    data: DataBundle,
    config: EngineConfig,
}

impl LocalEngine {
    /// Builds an engine over already-loaded records.
    #[must_use]
    pub fn new(data: DataBundle, config: EngineConfig) -> Self {
        Self { data, config }
    }

    /// Loads every record from any store and builds an engine.
    pub fn from_storage<S: LocalStorage + ?Sized>(
        storage: &S,
        config: EngineConfig,
    ) -> Result<Self> {
        Ok(Self::new(storage.load_all()?, config))
    }

    /// Returns the loaded records.
    #[must_use]
    pub const fn data(&self) -> &DataBundle {
        &self.data
    }

    /// Returns the active engine settings.
    #[must_use]
    pub const fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Returns the mutable engine settings.
    pub const fn config_mut(&mut self) -> &mut EngineConfig {
        &mut self.config
    }

    /// Replaces the primary group calculation mode.
    pub fn set_primary_group_calculation(&mut self, mode: PrimaryGroupMode) {
        self.config.primary_group_calculation = mode;
    }

    /// Replaces the prefix/suffix stacking settings.
    pub fn set_stack(&mut self, stack: StackConfig) {
        self.config.stack = stack;
    }

    /// Returns the configured default group, falling back to `default` when blank.
    #[must_use]
    pub fn default_group(&self) -> &str {
        let configured = self.config.default_group.trim();
        if configured.is_empty() {
            DEFAULT_GROUP
        } else {
            configured
        }
    }

    /// Returns the stored user, or the synthetic default-group user Gate builds for
    /// unknown UUIDs. The bool reports whether the record exists on disk.
    #[must_use]
    pub fn effective_user(&self, uuid: Uuid) -> (User, bool) {
        match self.data.users.get(&uuid) {
            Some(user) => (user.clone(), true),
            None => {
                let mut user = User::new(uuid, String::new());
                user.primary_group = self.default_group().to_owned();
                (user, false)
            }
        }
    }

    /// Evaluates a permission for a UUID against the loaded records at the current time.
    #[must_use]
    pub fn check(
        &self,
        uuid: Uuid,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> CheckResult {
        self.check_at(uuid, permission, contexts, now_unix())
    }

    /// Evaluates a permission for a UUID at a fixed Unix time.
    #[must_use]
    pub fn check_at(
        &self,
        uuid: Uuid,
        permission: &str,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> CheckResult {
        let (user, _found) = self.effective_user(uuid);
        self.evaluate_at(Some(&user), permission, contexts, now)
    }

    /// Evaluates a permission for a user at the current time.
    #[must_use]
    pub fn evaluate(
        &self,
        user: &User,
        permission: &str,
        contexts: &BTreeMap<String, String>,
    ) -> CheckResult {
        self.evaluate_at(Some(user), permission, contexts, now_unix())
    }

    /// Evaluates a permission following SPEC section 6.2.
    #[must_use]
    pub fn evaluate_at(
        &self,
        user: Option<&User>,
        permission: &str,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> CheckResult {
        let Some(user) = user else {
            return CheckResult {
                value: Tri::Undefined,
                source: "none (nil user)".to_owned(),
                node: None,
            };
        };
        let target = permission.trim().to_ascii_lowercase();

        if let Some((node, exact)) = select_best_node(&user.nodes, &target, contexts, now) {
            return CheckResult {
                value: if node.value { Tri::True } else { Tri::False },
                source: if exact {
                    "user:direct".to_owned()
                } else {
                    format!("user:wildcard ({})", node.key)
                },
                node: Some(node.clone()),
            };
        }

        for group in self.resolve_inherited_groups(user, contexts, now) {
            if let Some((node, exact)) = select_best_node(&group.nodes, &target, contexts, now) {
                return CheckResult {
                    value: if node.value { Tri::True } else { Tri::False },
                    source: if exact {
                        format!("group:{}", group.name)
                    } else {
                        format!("group:{}:wildcard ({})", group.name, node.key)
                    },
                    node: Some(node.clone()),
                };
            }
        }

        if let Some(result) = self.synthetic_user_group_check(user, &target, contexts, now) {
            return result;
        }

        CheckResult::undefined()
    }

    /// Evaluates a permission against one group and its parent hierarchy.
    #[must_use]
    pub fn group_permission_value_at(
        &self,
        group: Option<&Group>,
        permission: &str,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> CheckResult {
        let Some(group) = group else {
            return CheckResult {
                value: Tri::Undefined,
                source: "none (nil group)".to_owned(),
                node: None,
            };
        };
        let target = permission.trim().to_ascii_lowercase();
        for current in self.resolve_group_hierarchy(group, contexts, now) {
            if let Some((node, exact)) = select_best_node(&current.nodes, &target, contexts, now) {
                return CheckResult {
                    value: if node.value { Tri::True } else { Tri::False },
                    source: if exact {
                        format!("group:{}", current.name)
                    } else {
                        format!("group:{}:wildcard ({})", current.name, node.key)
                    },
                    node: Some(node.clone()),
                };
            }
        }
        CheckResult::undefined()
    }

    fn synthetic_user_group_check(
        &self,
        user: &User,
        target: &str,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> Option<CheckResult> {
        let primary_synthetic = |name: &str| CheckResult {
            value: Tri::True,
            source: format!("synthetic:primarygroup:{name}"),
            node: None,
        };
        let group_synthetic = |name: &str| CheckResult {
            value: Tri::True,
            source: format!("synthetic:group:{name}"),
            node: None,
        };
        if let Some(name) = target.strip_prefix("stonyperms.primarygroup.") {
            let name = name.trim();
            if !name.is_empty()
                && self
                    .resolve_primary_group_at(Some(user), contexts, now)
                    .eq_ignore_ascii_case(name)
            {
                return Some(primary_synthetic(name));
            }
            return None;
        }
        let name = target
            .strip_prefix("stonyperms.group.")
            .or_else(|| target.strip_prefix("group."))?
            .trim();
        if name.is_empty() {
            return None;
        }
        if self
            .resolve_primary_group_at(Some(user), contexts, now)
            .eq_ignore_ascii_case(name)
        {
            return Some(group_synthetic(name));
        }
        if self
            .resolve_inherited_groups(user, contexts, now)
            .iter()
            .any(|group| group.name.eq_ignore_ascii_case(name))
        {
            return Some(group_synthetic(name));
        }
        None
    }

    /// Resolves the effective primary group following SPEC section 6.3.
    #[must_use]
    pub fn resolve_primary_group_at(
        &self,
        user: Option<&User>,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> String {
        let default_group = self.default_group().to_owned();
        let Some(user) = user else {
            return default_group;
        };

        match self.config.primary_group_calculation {
            PrimaryGroupMode::ParentsByWeight => {
                let mut best: Option<&Group> = None;
                for parent in &user.parents {
                    if !parent.active(now, contexts) {
                        continue;
                    }
                    let name = parent.group.trim().to_ascii_lowercase();
                    let Some(group) = self.data.groups.get(&name) else {
                        continue;
                    };
                    let better = match best {
                        None => true,
                        Some(current) => {
                            group.weight > current.weight
                                || (group.weight == current.weight && group.name < current.name)
                        }
                    };
                    if better {
                        best = Some(group);
                    }
                }
                if let Some(group) = best {
                    return group.name.clone();
                }
            }
            PrimaryGroupMode::AllParentsByWeight => {
                if let Some(group) = self.resolve_inherited_groups(user, contexts, now).first() {
                    return group.name.clone();
                }
            }
            PrimaryGroupMode::Stored => {}
        }

        let primary = user.primary_group.trim().to_ascii_lowercase();
        if primary.is_empty() {
            default_group
        } else {
            primary
        }
    }

    /// Resolves the inherited group list for a user following SPEC section 6.1.
    ///
    /// The result is deduplicated, cycle-safe, and sorted by weight descending with the
    /// lowercase group name ascending as tie-breaker.
    #[must_use]
    pub fn resolve_inherited_groups(
        &self,
        user: &User,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> Vec<&Group> {
        let mut visited = BTreeSet::new();
        let mut resolved = Vec::new();
        for parent in &user.parents {
            if parent.active(now, contexts) {
                visit_group(
                    &parent.group,
                    &self.data.groups,
                    contexts,
                    now,
                    &mut visited,
                    &mut resolved,
                );
            }
        }
        if user.primary_group.is_empty() {
            visit_group(
                DEFAULT_GROUP,
                &self.data.groups,
                contexts,
                now,
                &mut visited,
                &mut resolved,
            );
        } else {
            visit_group(
                &user.primary_group,
                &self.data.groups,
                contexts,
                now,
                &mut visited,
                &mut resolved,
            );
        }
        sort_groups(&mut resolved);
        resolved
    }

    /// Resolves a group and its recursive parent hierarchy following SPEC section 6.1.
    #[must_use]
    pub fn resolve_group_hierarchy<'a>(
        &'a self,
        root: &'a Group,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> Vec<&'a Group> {
        let mut visited = BTreeSet::new();
        let mut resolved = Vec::new();
        visit_group_object(
            root,
            &self.data.groups,
            contexts,
            now,
            &mut visited,
            &mut resolved,
        );
        sort_groups(&mut resolved);
        resolved
    }

    /// Resolves the single prefix following SPEC section 7.1.
    #[must_use]
    pub fn prefix_at(
        &self,
        user: Option<&User>,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> String {
        self.affix_at(user, contexts, now, AffixKind::Prefix)
    }

    /// Resolves the single suffix following SPEC section 7.1.
    #[must_use]
    pub fn suffix_at(
        &self,
        user: Option<&User>,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> String {
        self.affix_at(user, contexts, now, AffixKind::Suffix)
    }

    /// Formats every active prefix following SPEC section 7.2.
    #[must_use]
    pub fn stacked_prefix_at(
        &self,
        user: Option<&User>,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> String {
        self.format_stacked_affix_at(user, contexts, now, AffixKind::Prefix)
    }

    /// Formats every active suffix following SPEC section 7.2.
    #[must_use]
    pub fn stacked_suffix_at(
        &self,
        user: Option<&User>,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> String {
        self.format_stacked_affix_at(user, contexts, now, AffixKind::Suffix)
    }

    /// Resolves every metadata key following SPEC section 7.3.
    #[must_use]
    pub fn resolve_all_meta_at(
        &self,
        user: Option<&User>,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> BTreeMap<String, String> {
        let mut result = BTreeMap::new();
        let Some(user) = user else {
            return result;
        };
        apply_meta_entries(&mut result, &user.meta_entries, &user.meta, contexts, now);
        for group in self.resolve_inherited_groups(user, contexts, now) {
            apply_meta_entries(&mut result, &group.meta_entries, &group.meta, contexts, now);
        }
        result
    }

    /// Resolves one metadata key with the case-insensitive fallback of SPEC section 7.3.
    #[must_use]
    pub fn meta_with_context_at(
        &self,
        user: Option<&User>,
        key: &str,
        contexts: &BTreeMap<String, String>,
        now: i64,
    ) -> Option<String> {
        let all = self.resolve_all_meta_at(user, contexts, now);
        if let Some(value) = all.get(key) {
            return Some(value.clone());
        }
        all.iter()
            .find(|(candidate, _)| candidate.eq_ignore_ascii_case(key))
            .map(|(_, value)| value.clone())
    }

    /// Builds an API-shaped [`Snapshot`] at the current time with a 30 second TTL.
    #[must_use]
    pub fn snapshot(&self, uuid: Uuid, contexts: &BTreeMap<String, String>) -> Snapshot {
        self.snapshot_at(uuid, contexts, now_unix(), 0, 30)
    }

    /// Builds an API-shaped [`Snapshot`] for a UUID and context set.
    ///
    /// Node order matches `/v1/players/{uuid}`: direct user nodes first, then group nodes in
    /// resolved order, each filtered for expiry and context.
    #[must_use]
    pub fn snapshot_at(
        &self,
        uuid: Uuid,
        contexts: &BTreeMap<String, String>,
        now: i64,
        revision: u64,
        ttl_seconds: i64,
    ) -> Snapshot {
        let (user, found) = self.effective_user(uuid);
        let resolved = self.resolve_inherited_groups(&user, contexts, now);

        let mut groups = Vec::with_capacity(resolved.len());
        for group in &resolved {
            groups.push(GroupRef {
                name: group.name.clone(),
                display_name: group.display_name().to_owned(),
                weight: group.weight,
            });
        }

        let mut nodes = Vec::new();
        for node in &user.nodes {
            if node.active(now, contexts) {
                nodes.push(api_node(node, "user", 0, true));
            }
        }
        for group in &resolved {
            let source = format!("group:{}", group.name);
            for node in &group.nodes {
                if node.active(now, contexts) {
                    nodes.push(api_node(node, &source, group.weight, false));
                }
            }
        }

        Snapshot {
            schema_version: 1,
            revision,
            generated_at: rfc3339(now),
            ttl_seconds,
            user: UserInfo {
                uuid: Some(uuid),
                username: user.username.clone(),
                primary_group: self.resolve_primary_group_at(Some(&user), contexts, now),
                synthetic: !found,
                meta: self.resolve_all_meta_at(Some(&user), contexts, now),
                prefix: self.prefix_at(Some(&user), contexts, now),
                suffix: self.suffix_at(Some(&user), contexts, now),
            },
            groups,
            nodes,
        }
    }

    fn affix_at(
        &self,
        user: Option<&User>,
        contexts: &BTreeMap<String, String>,
        now: i64,
        kind: AffixKind,
    ) -> String {
        let Some(user) = user else {
            return String::new();
        };
        let stacking_enabled = match kind {
            AffixKind::Prefix => self.config.stack.prefix_enabled,
            AffixKind::Suffix => self.config.stack.suffix_enabled,
        };
        if stacking_enabled {
            let stacked = self.format_stacked_affix_at(Some(user), contexts, now, kind);
            if !stacked.is_empty() {
                return stacked;
            }
        }

        if let Some(best) = highest_active_affix(user_affixes(user, kind), contexts, now) {
            return best.value.clone();
        }

        let primary = self.resolve_primary_group_at(Some(user), contexts, now);
        if !primary.is_empty()
            && primary != DEFAULT_GROUP
            && let Some(group) = self.data.groups.get(&primary)
            && let Some(best) = highest_active_affix(group_affixes(group, kind), contexts, now)
        {
            return best.value.clone();
        }

        let mut highest: Option<&Affix> = None;
        for group in self.resolve_inherited_groups(user, contexts, now) {
            let Some(candidate) = highest_active_affix(group_affixes(group, kind), contexts, now)
            else {
                continue;
            };
            let better = match highest {
                None => true,
                Some(current) => {
                    candidate.priority > current.priority
                        || (candidate.priority == current.priority
                            && candidate.contexts.len() > current.contexts.len())
                }
            };
            if better {
                highest = Some(candidate);
            }
        }
        highest.map_or_else(String::new, |affix| affix.value.clone())
    }

    fn format_stacked_affix_at(
        &self,
        user: Option<&User>,
        contexts: &BTreeMap<String, String>,
        now: i64,
        kind: AffixKind,
    ) -> String {
        let Some(user) = user else {
            return String::new();
        };
        let (start, mid, end) = match kind {
            AffixKind::Prefix => (
                &self.config.stack.prefix_start_spacer,
                &self.config.stack.prefix_mid_spacer,
                &self.config.stack.prefix_end_spacer,
            ),
            AffixKind::Suffix => (
                &self.config.stack.suffix_start_spacer,
                &self.config.stack.suffix_mid_spacer,
                &self.config.stack.suffix_end_spacer,
            ),
        };

        let mut ranked: Vec<RankedAffix<'_>> = Vec::new();
        let mut order = 0;
        for affix in user_affixes(user, kind) {
            if affix.active(now, contexts) && !affix.value.is_empty() {
                ranked.push(RankedAffix {
                    priority: affix.priority,
                    contexts: affix.contexts.len(),
                    order,
                    value: &affix.value,
                });
                order += 1;
            }
        }
        for group in self.resolve_inherited_groups(user, contexts, now) {
            for affix in group_affixes(group, kind) {
                if affix.active(now, contexts) && !affix.value.is_empty() {
                    ranked.push(RankedAffix {
                        priority: affix.priority,
                        contexts: affix.contexts.len(),
                        order,
                        value: &affix.value,
                    });
                    order += 1;
                }
            }
        }
        if ranked.is_empty() {
            return String::new();
        }
        ranked.sort_by(|left, right| {
            right
                .priority
                .cmp(&left.priority)
                .then_with(|| right.contexts.cmp(&left.contexts))
                .then_with(|| left.order.cmp(&right.order))
        });

        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut values: Vec<&str> = Vec::with_capacity(ranked.len());
        for affix in ranked {
            if self.config.stack.deduplicate && !seen.insert(affix.value) {
                continue;
            }
            values.push(affix.value);
        }
        if values.is_empty() {
            return String::new();
        }
        format!("{start}{}{end}", values.join(mid))
    }
}

/// One affix candidate with the ranking metadata used by SPEC section 7.2.
struct RankedAffix<'a> {
    priority: i32,
    contexts: usize,
    order: usize,
    value: &'a str,
}

fn api_node(node: &Node, source: &str, weight: i32, user: bool) -> model::Node {
    model::Node {
        key: node.key.clone(),
        value: node.value,
        contexts: node.contexts.clone(),
        expiry: node.expiry,
        source: source.to_owned(),
        weight,
        user,
    }
}

fn user_affixes(user: &User, kind: AffixKind) -> &[Affix] {
    match kind {
        AffixKind::Prefix => &user.prefixes,
        AffixKind::Suffix => &user.suffixes,
    }
}

fn group_affixes(group: &Group, kind: AffixKind) -> &[Affix] {
    match kind {
        AffixKind::Prefix => &group.prefixes,
        AffixKind::Suffix => &group.suffixes,
    }
}

fn highest_active_affix<'a>(
    affixes: &'a [Affix],
    contexts: &BTreeMap<String, String>,
    now: i64,
) -> Option<&'a Affix> {
    let mut highest: Option<&Affix> = None;
    for affix in affixes {
        if !affix.active(now, contexts) {
            continue;
        }
        let better = match highest {
            None => true,
            Some(current) => {
                affix.priority > current.priority
                    || (affix.priority == current.priority
                        && affix.contexts.len() > current.contexts.len())
            }
        };
        if better {
            highest = Some(affix);
        }
    }
    highest
}

fn apply_meta_entries(
    result: &mut BTreeMap<String, String>,
    entries: &[MetaEntry],
    static_meta: &BTreeMap<String, String>,
    contexts: &BTreeMap<String, String>,
    now: i64,
) {
    let mut matching: Vec<&MetaEntry> = entries
        .iter()
        .filter(|entry| entry.active(now, contexts))
        .collect();
    matching.sort_by(|left, right| {
        right
            .contexts
            .len()
            .cmp(&left.contexts.len())
            .then_with(|| right.priority.cmp(&left.priority))
    });
    for entry in matching {
        result
            .entry(entry.key.clone())
            .or_insert_with(|| entry.value.clone());
    }
    for (key, value) in static_meta {
        result.entry(key.clone()).or_insert_with(|| value.clone());
    }
}

fn sort_groups(groups: &mut [&Group]) {
    groups.sort_by(|left, right| {
        right
            .weight
            .cmp(&left.weight)
            .then_with(|| left.name.cmp(&right.name))
    });
}

fn visit_group<'a>(
    name: &str,
    groups: &'a BTreeMap<String, Group>,
    contexts: &BTreeMap<String, String>,
    now: i64,
    visited: &mut BTreeSet<String>,
    resolved: &mut Vec<&'a Group>,
) {
    let name = name.trim().to_ascii_lowercase();
    if name.is_empty() || !visited.insert(name.clone()) {
        return;
    }
    let Some(group) = groups.get(&name) else {
        return;
    };
    push_group(group, groups, contexts, now, visited, resolved);
}

fn visit_group_object<'a>(
    group: &'a Group,
    groups: &'a BTreeMap<String, Group>,
    contexts: &BTreeMap<String, String>,
    now: i64,
    visited: &mut BTreeSet<String>,
    resolved: &mut Vec<&'a Group>,
) {
    let name = group.name.trim().to_ascii_lowercase();
    if !visited.insert(name) {
        return;
    }
    push_group(group, groups, contexts, now, visited, resolved);
}

fn push_group<'a>(
    group: &'a Group,
    groups: &'a BTreeMap<String, Group>,
    contexts: &BTreeMap<String, String>,
    now: i64,
    visited: &mut BTreeSet<String>,
    resolved: &mut Vec<&'a Group>,
) {
    resolved.push(group);
    for parent in &group.parents {
        if parent.active(now, contexts) {
            visit_group(&parent.group, groups, contexts, now, visited, resolved);
        }
    }
}

fn rfc3339(timestamp: i64) -> String {
    time::OffsetDateTime::from_unix_timestamp(timestamp)
        .ok()
        .and_then(|value| {
            value
                .format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_default()
}

fn regex_cache() -> &'static Mutex<RegexCache> {
    static CACHE: OnceLock<Mutex<RegexCache>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(RegexCache::default()))
}

#[derive(Default)]
struct RegexCache {
    compiled: BTreeMap<String, Regex>,
    order: VecDeque<String>,
}

fn compile_pattern(pattern: &str) -> Option<Regex> {
    let mut cache = regex_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(compiled) = cache.compiled.get(pattern) {
        return Some(compiled.clone());
    }
    let compiled = RegexBuilder::new(&format!("^(?:{pattern})$"))
        .case_insensitive(true)
        .build()
        .ok()?;
    if cache.order.len() >= MAX_COMPILED_REGEX_CACHE
        && let Some(oldest) = cache.order.pop_front()
    {
        cache.compiled.remove(&oldest);
    }
    cache.order.push_back(pattern.to_owned());
    cache.compiled.insert(pattern.to_owned(), compiled.clone());
    Some(compiled)
}

/// Matches one stored node key against a permission, per SPEC section 4.
///
/// Returns the shared [`MatchResult`] used by the API resolver so both code paths agree on
/// exactness and specificity.
#[must_use]
pub fn evaluate_node_match(node_key: &str, target_permission: &str) -> MatchResult {
    let key = node_key.trim();
    let target = target_permission.trim().to_ascii_lowercase();
    if key.is_empty() || target.is_empty() {
        return MatchResult::default();
    }

    let lower_key = key.to_ascii_lowercase();
    if lower_key.starts_with("r=") {
        let pattern = key.get(2..).unwrap_or_default().trim();
        if pattern.is_empty() {
            return MatchResult::default();
        }
        let Some(compiled) = compile_pattern(pattern) else {
            return MatchResult::default();
        };
        if !compiled.is_match(&target) {
            return MatchResult::default();
        }
        return MatchResult {
            matched: true,
            exact: false,
            specificity: pattern.len(),
        };
    }

    if !lower_key.contains(['{', '(']) {
        if lower_key == target {
            return MatchResult {
                matched: true,
                exact: true,
                specificity: target.len() + 1,
            };
        }
        if lower_key == "*" {
            return MatchResult {
                matched: true,
                exact: false,
                specificity: 1,
            };
        }
        if lower_key.ends_with(".*") {
            let prefix = &lower_key[..lower_key.len() - 1];
            if target.starts_with(prefix) {
                return MatchResult {
                    matched: true,
                    exact: false,
                    specificity: prefix.len(),
                };
            }
        }
        return MatchResult::default();
    }

    let mut matched = false;
    let mut best_score = 0;
    for candidate in model::expand_shorthand(&lower_key) {
        if candidate == target {
            return MatchResult {
                matched: true,
                exact: true,
                specificity: target.len(),
            };
        }
        if candidate == "*" {
            matched = true;
            best_score = best_score.max(1);
        } else if candidate.ends_with(".*") {
            let prefix = &candidate[..candidate.len() - 1];
            if target.starts_with(prefix) && prefix.len() > best_score {
                matched = true;
                best_score = prefix.len();
            }
        }
    }
    MatchResult {
        matched,
        exact: false,
        specificity: best_score,
    }
}

/// Picks the winning node of one entity per SPEC section 5.
///
/// Returns the node and whether its match was exact. Ties keep the earlier slice entry.
#[must_use]
pub fn select_best_node<'a>(
    nodes: &'a [Node],
    permission: &str,
    contexts: &BTreeMap<String, String>,
    now: i64,
) -> Option<(&'a Node, bool)> {
    let target = permission.trim().to_ascii_lowercase();
    let mut best: Option<(&Node, bool, usize)> = None;
    for node in nodes {
        if !node.active(now, contexts) {
            continue;
        }
        let matched = evaluate_node_match(&node.key, &target);
        if !matched.matched {
            continue;
        }
        let better = match best {
            None => true,
            Some((current, current_exact, current_specificity)) => {
                if matched.exact != current_exact {
                    matched.exact
                } else if matched.exact {
                    if node.contexts.len() != current.contexts.len() {
                        node.contexts.len() > current.contexts.len()
                    } else if matched.specificity != current_specificity {
                        matched.specificity > current_specificity
                    } else {
                        !node.value && current.value
                    }
                } else if matched.specificity != current_specificity {
                    matched.specificity > current_specificity
                } else if node.contexts.len() != current.contexts.len() {
                    node.contexts.len() > current.contexts.len()
                } else {
                    !node.value && current.value
                }
            }
        };
        if better {
            best = Some((node, matched.exact, matched.specificity));
        }
    }
    best.map(|(node, exact, _)| (node, exact))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local::model::Inheritance;

    #[test]
    fn synthetic_labels_match_java_and_do_not_apply_to_groups() {
        let mut vip = Group::new("vip", 50);
        vip.parents.push(Inheritance {
            group: "default".to_owned(),
            ..Inheritance::default()
        });
        let default = Group::new("default", 0);
        let mut groups = BTreeMap::new();
        groups.insert("default".to_owned(), default);
        groups.insert("vip".to_owned(), vip.clone());
        let engine = LocalEngine::new(
            DataBundle {
                groups,
                ..DataBundle::default()
            },
            EngineConfig::default(),
        );
        let mut user = User::new(Uuid::new_v4(), "Tester");
        user.primary_group = "vip".to_owned();
        let ctx = BTreeMap::new();

        let primary = engine.evaluate_at(Some(&user), "stonyperms.primarygroup.vip", &ctx, 1000);
        assert_eq!(primary.value, Tri::True);
        assert_eq!(primary.source, "synthetic:primarygroup:vip");

        let grp = engine.evaluate_at(Some(&user), "stonyperms.group.default", &ctx, 1000);
        assert_eq!(grp.value, Tri::True);
        assert_eq!(grp.source, "synthetic:group:default");

        let short_grp = engine.evaluate_at(Some(&user), "group.vip", &ctx, 1000);
        assert_eq!(short_grp.value, Tri::True);
        assert_eq!(short_grp.source, "synthetic:group:vip");

        let group_primary =
            engine.group_permission_value_at(Some(&vip), "stonyperms.primarygroup.vip", &ctx, 1000);
        assert_eq!(group_primary.value, Tri::Undefined);
        assert_eq!(group_primary.source, "default (undefined)");

        let group_membership =
            engine.group_permission_value_at(Some(&vip), "group.default", &ctx, 1000);
        assert_eq!(group_membership.value, Tri::Undefined);
        assert_eq!(group_membership.source, "default (undefined)");
    }
}
