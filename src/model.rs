//! Core data types: variables, scopes, diffing and `%VAR%` expansion.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Windows caps a single environment variable at 32,767 UTF-16 units.
pub const MAX_VALUE_LEN: usize = 32_767;
/// The length the built-in Windows editor stops at.
pub const NATIVE_EDITOR_LIMIT: usize = 2_047;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    User,
    System,
}

impl Scope {
    pub const ALL: [Scope; 2] = [Scope::User, Scope::System];

    pub fn label(self) -> &'static str {
        match self {
            Scope::User => "User",
            Scope::System => "System",
        }
    }

    pub fn lower(self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::System => "system",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub struct Var {
    pub name: String,
    pub value: String,
    /// Stored as `REG_EXPAND_SZ` (Windows expands `%VAR%` references) rather than `REG_SZ`.
    #[serde(default)]
    pub expand: bool,
}

impl Var {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        let value = value.into();
        Var {
            name: name.into(),
            expand: has_reference(&value),
            value,
        }
    }

    /// Length as Windows counts it.
    pub fn len_utf16(&self) -> usize {
        self.value.encode_utf16().count()
    }
}

#[derive(Clone, Default, PartialEq, Debug, Serialize, Deserialize)]
pub struct EnvSet {
    #[serde(default)]
    pub user: Vec<Var>,
    #[serde(default)]
    pub system: Vec<Var>,
}

impl EnvSet {
    pub fn get(&self, scope: Scope) -> &Vec<Var> {
        match scope {
            Scope::User => &self.user,
            Scope::System => &self.system,
        }
    }

    pub fn get_mut(&mut self, scope: Scope) -> &mut Vec<Var> {
        match scope {
            Scope::User => &mut self.user,
            Scope::System => &mut self.system,
        }
    }

    pub fn find(&self, scope: Scope, name: &str) -> Option<&Var> {
        self.get(scope).iter().find(|v| ieq(&v.name, name))
    }

    pub fn find_mut(&mut self, scope: Scope, name: &str) -> Option<&mut Var> {
        self.get_mut(scope).iter_mut().find(|v| ieq(&v.name, name))
    }

    /// Insert or replace (matching the name case-insensitively).
    pub fn set(&mut self, scope: Scope, var: Var) {
        match self.find_mut(scope, &var.name) {
            Some(v) => *v = var,
            None => self.get_mut(scope).push(var),
        }
    }

    pub fn remove(&mut self, scope: Scope, name: &str) {
        self.get_mut(scope).retain(|v| !ieq(&v.name, name));
    }

    pub fn total(&self) -> usize {
        self.user.len() + self.system.len()
    }
}

/// Environment variable names are case-insensitive on Windows.
pub fn ieq(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

/// True when `s` contains something shaped like a `%NAME%` reference.
pub fn has_reference(s: &str) -> bool {
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        let after = &rest[i + 1..];
        match after.find('%') {
            Some(j) => {
                let name = &after[..j];
                if !name.is_empty() && !name.contains([' ', ';', '\\', '/', '=']) {
                    return true;
                }
                rest = &after[j..];
            }
            None => return false,
        }
    }
    false
}

// ───────────────────────────── lists ─────────────────────────────

const ALWAYS_LIST: [&str; 3] = ["PATH", "PATHEXT", "PSMODULEPATH"];

pub fn looks_like_list(name: &str, value: &str) -> bool {
    value.contains(';') || ALWAYS_LIST.iter().any(|n| name.eq_ignore_ascii_case(n))
}

pub fn split_list(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

pub fn join_list(items: &[String]) -> String {
    items.join(";")
}

pub fn looks_secret(name: &str) -> bool {
    let n = name.to_ascii_uppercase();
    const NEEDLES: [&str; 12] = [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "PASSPHRASE",
        "APIKEY",
        "API_KEY",
        "ACCESS_KEY",
        "PRIVATE_KEY",
        "CREDENTIAL",
        "CLIENT_KEY",
        "AUTH_KEY",
    ];
    NEEDLES.iter().any(|k| n.contains(k))
        || ["_PWD", "_PAT", "_PASS", "_KEY"].iter().any(|s| n.ends_with(s))
        || n.contains("_PASS_")

}

/// `C:\…` or `C:/…` — the only shape the background validator checks on disk.
pub fn is_abs_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// Key used to compare two paths for equality (duplicates, validation cache).
pub fn path_key(s: &str) -> String {
    let t = s.trim().trim_matches('"').replace('/', "\\");
    let t = if t.len() > 3 { t.trim_end_matches('\\') } else { &t };
    t.to_lowercase()
}

// ───────────────────────────── diff ─────────────────────────────

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "lowercase")]
pub enum ChangeOp {
    Set { value: String, expand: bool },
    Delete,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
pub struct Change {
    pub scope: Scope,
    pub name: String,
    #[serde(flatten)]
    pub op: ChangeOp,
}

/// Names of the `%NAME%` references in `s`, in order (as written, not lowercased).
pub fn references(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        let after = &rest[i + 1..];
        let Some(j) = after.find('%') else { break };
        let name = &after[..j];
        if !name.is_empty() && !name.contains([' ', ';', '\\', '/', '=']) {
            out.push(name.to_owned());
            rest = &after[j + 1..];
        } else {
            rest = &after[j..];
        }
    }
    out
}

/// What applying would do: the registry writes, and the order the values end up in.
///
/// Windows builds a new process's environment from the registry like this, per scope
/// (system first, then user): every `REG_SZ` value is set, then every `REG_EXPAND_SZ`
/// value is expanded **once, in registry order**. So an expand value that refers to
/// another expand value only resolves when that one comes earlier in the key.
/// Registry order is creation order and the only way to move a value is to delete and
/// re-create it, so the plan re-creates values where needed to keep references working.
pub struct Plan {
    pub changes: Vec<Change>,
    /// `work`, in the registry order it will have after applying.
    pub env: EnvSet,
}

/// The expand-to-expand references Windows resolves in order (see [`Plan`]).
fn ordered_deps(var: &Var, scope_vars: &[Var]) -> Vec<String> {
    if !var.expand {
        return Vec::new();
    }
    references(&var.value)
        .into_iter()
        .map(|r| r.to_lowercase())
        .filter(|r| *r != var.name.to_lowercase())
        .filter(|r| scope_vars.iter().any(|v| v.expand && v.name.to_lowercase() == *r))
        .collect()
}

/// The registry writes that turn `saved` into `work`. Only variables that differ are
/// touched, plus any that must be re-created so their references resolve. `force`
/// (scope, lowercase name) asks for a variable to be re-created into a working position
/// even when nothing about it changed.
pub fn plan(saved: &EnvSet, work: &EnvSet, force: &std::collections::HashSet<(Scope, String)>) -> Plan {
    let mut changes = Vec::new();
    let mut env = EnvSet::default();
    for scope in Scope::ALL {
        let (old, new) = (saved.get(scope), work.get(scope));
        let lc = |v: &Var| v.name.to_lowercase();
        let old_of = |n: &Var| old.iter().find(|o| ieq(&o.name, &n.name));

        for o in old {
            if !new.iter().any(|n| ieq(&n.name, &o.name)) {
                changes.push(Change { scope, name: o.name.clone(), op: ChangeOp::Delete });
            }
        }

        // `tail`: written at the end of the key (new, renamed, or moved for ordering).
        let mut tail: Vec<String> = new
            .iter()
            .filter(|n| match old_of(n) {
                None => true,
                Some(o) => o.name != n.name || force.contains(&(scope, lc(n))),
            })
            .map(lc)
            .collect();
        let changed = |n: &Var| old_of(n).is_some_and(|o| o.value != n.value || o.expand != n.expand);
        // Kept in place, in their current registry order.
        let pos = |name: &str| old.iter().position(|o| o.name.to_lowercase() == name);
        loop {
            let mut moved = false;
            for n in new {
                let name = lc(n);
                if tail.contains(&name) {
                    continue;
                }
                let me = pos(&name);
                let broken = ordered_deps(n, new).iter().any(|d| {
                    // A dependency that gets (re)written at the end always lands after us,
                    // and would break us even if we are untouched.
                    tail.contains(d) || (changed(n) && pos(d) > me)
                });
                if broken {
                    tail.push(name);
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }

        // Dependencies first within the tail; keep the existing order otherwise.
        let mut ordered: Vec<String> = Vec::new();
        fn visit(name: &str, new: &[Var], tail: &[String], ordered: &mut Vec<String>, stack: &mut Vec<String>) {
            if ordered.iter().any(|o| o == name) || stack.iter().any(|s| s == name) {
                return; // done, or a cycle (which no order can satisfy)
            }
            stack.push(name.to_owned());
            if let Some(v) = new.iter().find(|v| v.name.to_lowercase() == name) {
                for d in ordered_deps(v, new) {
                    if tail.contains(&d) {
                        visit(&d, new, tail, ordered, stack);
                    }
                }
            }
            stack.pop();
            ordered.push(name.to_owned());
        }
        let in_tail_order: Vec<String> = new.iter().map(lc).filter(|n| tail.contains(n)).collect();
        for name in &in_tail_order {
            visit(name, new, &tail, &mut ordered, &mut Vec::new());
        }

        let set = |n: &Var| Change {
            scope,
            name: n.name.clone(),
            op: ChangeOp::Set { value: n.value.clone(), expand: n.expand },
        };
        let mut final_order: Vec<Var> = Vec::new();
        for o in old {
            if let Some(n) = new.iter().find(|n| ieq(&n.name, &o.name)).filter(|n| !tail.contains(&lc(n))) {
                if changed(n) {
                    changes.push(set(n));
                }
                final_order.push(n.clone());
            }
        }
        for name in &ordered {
            let n = new.iter().find(|v| v.name.to_lowercase() == *name).expect("tail names come from work");
            if let Some(o) = old_of(n) {
                // Removing first puts the new value at the end (and fixes the letter case).
                changes.push(Change { scope, name: o.name.clone(), op: ChangeOp::Delete });
            }
            changes.push(set(n));
            final_order.push(n.clone());
        }
        *env.get_mut(scope) = final_order;
    }
    Plan { changes, env }
}

/// [`plan`] without forced re-creates, writes only.
#[cfg(test)]
pub fn diff(saved: &EnvSet, work: &EnvSet) -> Vec<Change> {
    plan(saved, work, &Default::default()).changes
}

/// Replay `pending` on top of a freshly read environment, so edits survive a
/// reload without undoing whatever changed in the registry meanwhile.
pub fn rebase(fresh: &EnvSet, pending: &[Change]) -> EnvSet {
    let mut env = fresh.clone();
    for c in pending {
        match &c.op {
            ChangeOp::Delete => env.remove(c.scope, &c.name),
            ChangeOp::Set { value, expand } => {
                env.set(c.scope, Var { name: c.name.clone(), value: value.clone(), expand: *expand })
            }
        }
    }
    env
}

/// How many variables the change list touches (a re-create counts once).
pub fn changed_var_count(changes: &[Change]) -> usize {
    let mut seen: Vec<(Scope, String)> = Vec::new();
    for c in changes {
        let key = (c.scope, c.name.to_lowercase());
        if !seen.contains(&key) {
            seen.push(key);
        }
    }
    seen.len()
}

// ───────────────────────────── expansion ─────────────────────────────

struct Slot {
    /// The value as Windows ends up with it.
    value: String,
    /// `REG_EXPAND_SZ` values only become visible once their turn comes.
    expand: bool,
    /// Registry position within its scope.
    idx: usize,
}

/// Resolves `%VAR%` references exactly the way Windows does when it builds a new
/// process's environment (see [`Plan`]): one pass per value, in registry order, so a
/// reference to an expand value that comes later stays as literal `%NAME%` text.
///
/// Give it the environment in registry order, normally [`Plan::env`].
pub struct Expander {
    /// Volatile variables (USERPROFILE, APPDATA, ProgramFiles…) that are not stored
    /// under the Environment keys; they come from this process.
    base: HashMap<String, String>,
    sys: HashMap<String, Slot>,
    user: HashMap<String, Slot>,
}

impl Expander {
    pub fn new(env: &EnvSet) -> Self {
        let mut base: HashMap<String, String> = std::env::vars_os()
            .filter_map(|(k, v)| Some((k.into_string().ok()?.to_lowercase(), v.into_string().ok()?)))
            .collect();
        for v in env.user.iter().chain(&env.system) {
            base.remove(&v.name.to_lowercase());
        }
        let mut ex = Expander { base, sys: HashMap::new(), user: HashMap::new() };
        for scope in [Scope::System, Scope::User] {
            let vars = env.get(scope);
            // Plain values first, all at once; then expand values one by one in order.
            for (idx, v) in vars.iter().enumerate().filter(|(_, v)| !v.expand) {
                ex.map_mut(scope).insert(v.name.to_lowercase(), Slot { value: v.value.clone(), expand: false, idx });
            }
            for (idx, v) in vars.iter().enumerate().filter(|(_, v)| v.expand) {
                let value = ex.expand_at(scope, Some(idx), &v.value);
                ex.map_mut(scope).insert(v.name.to_lowercase(), Slot { value, expand: true, idx });
            }
        }
        ex
    }

    fn map_mut(&mut self, scope: Scope) -> &mut HashMap<String, Slot> {
        match scope {
            Scope::User => &mut self.user,
            Scope::System => &mut self.sys,
        }
    }

    /// The value `%name%` resolves to for the value at registry position `at` in `scope`
    /// (`None`: after everything, as a new process sees it).
    fn lookup(&self, scope: Scope, at: Option<usize>, name: &str) -> Option<&str> {
        let visible = |s: &Slot, own: bool| !own || !s.expand || at.is_none_or(|at| s.idx < at);
        if scope == Scope::User
            && let Some(s) = self.user.get(name).filter(|s| visible(s, true))
        {
            return Some(&s.value);
        }
        if let Some(s) = self.sys.get(name).filter(|s| visible(s, scope == Scope::System)) {
            return Some(&s.value);
        }
        self.base.get(name).map(String::as_str)
    }

    fn expand_at(&self, scope: Scope, at: Option<usize>, s: &str) -> String {
        let mut out = String::with_capacity(s.len() + 16);
        let mut rest = s;
        while let Some(i) = rest.find('%') {
            out.push_str(&rest[..i]);
            let after = &rest[i + 1..];
            match after.find('%') {
                Some(j) if j > 0 => match self.lookup(scope, at, &after[..j].to_lowercase()) {
                    Some(v) => {
                        out.push_str(v);
                        rest = &after[j + 1..];
                    }
                    None => {
                        out.push('%');
                        rest = after;
                    }
                },
                _ => {
                    out.push('%');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        out
    }

    /// Expand `s` as it would be in a value written at the end of `scope`'s key
    /// (every other value visible). Use for previews of text being edited.
    pub fn expand(&self, scope: Scope, s: &str) -> String {
        self.expand_at(scope, None, s)
    }

    /// Expand `s` (all or part of variable `name`'s value) the way Windows does for that
    /// variable, given its registry position.
    pub fn expand_in(&self, scope: Scope, name: &str, s: &str) -> String {
        let at = match scope {
            Scope::User => self.user.get(&name.to_lowercase()),
            Scope::System => self.sys.get(&name.to_lowercase()),
        }
        .map(|s| s.idx);
        self.expand_at(scope, at.or(Some(usize::MAX)), s)
    }

    /// True when `%name%` means something somewhere in `scope` (even if not yet at
    /// the point a given value is expanded).
    pub fn defined(&self, scope: Scope, name: &str) -> bool {
        self.lookup(scope, None, &name.to_lowercase()).is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> EnvSet {
        EnvSet {
            user: vec![
                Var::new("GOPATH", r"%ENVOY_T_ROOT%\go"),
                Var::new("Path", r"%GOPATH%\bin;C:\x"),
            ],
            system: vec![Var::new("ENVOY_T_ROOT", r"C:\Root"), Var::new("Path", r"%GOPATH%\sys")],
        }
    }

    #[test]
    fn expands_nested_and_respects_scope() {
        let e = Expander::new(&env());
        assert_eq!(e.expand(Scope::User, r"%gopath%\bin"), r"C:\Root\go\bin");
        // System scope cannot see the user-only GOPATH.
        assert_eq!(e.expand(Scope::System, r"%GOPATH%\sys"), r"%GOPATH%\sys");
        assert_eq!(e.expand(Scope::User, "100% %nope% %"), "100% %nope% %");
    }

    #[test]
    fn diff_only_touches_what_changed() {
        let saved = env();
        let mut work = saved.clone();
        assert!(diff(&saved, &work).is_empty());
        work.remove(Scope::User, "gopath");
        work.set(Scope::System, Var::new("NEW", "1"));
        work.find_mut(Scope::User, "PATH").unwrap().name = "PATH".into();
        let d = diff(&saved, &work);
        assert_eq!(d.len(), 4);
        assert_eq!(changed_var_count(&d), 3);
        assert!(d.contains(&Change { scope: Scope::User, name: "GOPATH".into(), op: ChangeOp::Delete }));
        assert!(d.contains(&Change { scope: Scope::User, name: "Path".into(), op: ChangeOp::Delete }));
    }

    fn ex(name: &str, value: &str) -> Var {
        Var { name: name.into(), value: value.into(), expand: true }
    }

    #[test]
    fn expansion_follows_registry_order_like_windows() {
        // Mirrors what CreateEnvironmentBlock produced on a real machine.
        let env = EnvSet {
            user: vec![
                ex("B", r"%A%\b"), // created before A: stays literal
                ex("A", r"C:\a"),
                ex("C", r"%A%\c"),        // after A: resolves
                ex("D", r"%C%\d"),        // chains in order
                ex("X", r"%PLAIN%\x"),    // plain values are always visible
                Var { name: "PLAIN".into(), value: r"C:\plain".into(), expand: false },
                Var { name: "SZ".into(), value: r"%PLAIN%".into(), expand: false },
            ],
            system: vec![],
        };
        let e = Expander::new(&env);
        let v = |n: &str| e.expand_in(Scope::User, n, &env.find(Scope::User, n).unwrap().value);
        assert_eq!(v("B"), r"%A%\b");
        assert_eq!(v("C"), r"C:\a\c");
        assert_eq!(v("D"), r"C:\a\c\d");
        assert_eq!(v("X"), r"C:\plain\x");
        // As a new process sees it, everything earlier is resolved.
        assert_eq!(e.expand(Scope::User, r"%B%"), r"%A%\b");
    }

    #[test]
    fn plan_recreates_values_so_references_resolve() {
        let none = Default::default();
        // Moving entries into a new expand variable referenced from an existing Path.
        let saved = EnvSet { user: vec![Var::new("Path", r"C:\a;C:\b")], system: vec![] };
        let mut work = saved.clone();
        work.set(Scope::User, Var::new("Path", r"%TOOLS%;C:\b"));
        work.set(Scope::User, Var::new("TOOLS", r"%USERPROFILE%\tools"));
        let p = plan(&saved, &work, &none);
        let names: Vec<_> = p.env.user.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["TOOLS", "Path"]);
        let set = |n: &str, v: &str| Change {
            scope: Scope::User,
            name: n.into(),
            op: ChangeOp::Set { value: v.into(), expand: true },
        };
        assert_eq!(
            p.changes,
            [
                set("TOOLS", r"%USERPROFILE%\tools"),
                Change { scope: Scope::User, name: "Path".into(), op: ChangeOp::Delete },
                set("Path", r"%TOOLS%;C:\b"),
            ]
        );

        // An untouched dependent is re-created when what it refers to moves to the end.
        let saved = EnvSet { user: vec![ex("A", r"C:\a"), ex("B", r"%A%\b")], system: vec![] };
        let mut work = saved.clone();
        work.find_mut(Scope::User, "A").unwrap().name = "a".into();
        let p = plan(&saved, &work, &none);
        assert_eq!(p.env.user.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["a", "B"]);
        assert_eq!(changed_var_count(&p.changes), 2);

        // A value change alone keeps things in place when the order already works.
        let mut work = saved.clone();
        work.find_mut(Scope::User, "A").unwrap().value = r"C:\z".into();
        assert_eq!(plan(&saved, &work, &none).changes.len(), 1);

        // An existing misorder is only touched when asked.
        let saved = EnvSet { user: vec![ex("B", r"%A%\b"), ex("A", r"C:\a")], system: vec![] };
        assert!(plan(&saved, &saved, &none).changes.is_empty());
        let force = [(Scope::User, "b".to_owned())].into_iter().collect();
        let p = plan(&saved, &saved, &force);
        assert_eq!(p.env.user.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["A", "B"]);
        assert_eq!(Expander::new(&p.env).expand(Scope::User, "%B%"), r"C:\a\b");
    }

    #[test]
    fn helpers() {
        assert!(has_reference(r"%A%\bin"));
        assert!(!has_reference("50% off; 20% more"));
        assert_eq!(split_list("a; b;;c;"), vec!["a", "b", "c"]);
        assert!(looks_like_list("Path", "single"));
        assert!(looks_secret("GITHUB_TOKEN") && !looks_secret("EDITOR"));
        assert_eq!(path_key(r#""C:/Tools/Bin\""#), r"c:\tools\bin");
        assert!(is_abs_path(r"C:\x") && !is_abs_path(".COM"));
    }
}
