//! Custom routes of a project (vault/CONTRACT.md §8 and §14): an ordered
//! list of `{"pattern", "function"}` saved in `<data>/projects/<p>/routes.json`.
//!
//! A pattern is `/`-separated segments: a literal matches the same segment,
//! `:name` matches any one non-empty segment and captures it, and a final
//! `*` matches the rest of the path, zero or more segments, captured as `*`.
//! A request `/<p>/<rest>` whose first segment is not a function is
//! compared with the patterns in order, and the first match wins
//! (vault/CONTRACT.md D26).

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::RwLock;

use serde::Deserialize;
use serde::Serialize;

use crate::store::check_name;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Segment {
    Literal(String),
    Param(String),
    Rest,
}

/// A parsed route pattern such as `/s/:code` or `/api/*`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pattern(Vec<Segment>);

/// Segments of a path: `/` is none, `/a/b` is `a` and `b`.
fn segments(path: &str) -> Vec<&str> {
    let path = path.strip_prefix('/').unwrap_or(path);
    if path.is_empty() {
        Vec::new()
    } else {
        path.split('/').collect()
    }
}

impl Pattern {
    pub fn parse(pattern: &str) -> Result<Pattern, String> {
        let invalid = |why: &str| format!("invalid route pattern {pattern:?}: {why}");
        if !pattern.starts_with('/') {
            return Err(invalid("it must start with /"));
        }
        let parts = segments(pattern);
        let mut parsed = Vec::with_capacity(parts.len());
        for (index, part) in parts.iter().enumerate() {
            let segment = if *part == "*" {
                if index + 1 != parts.len() {
                    return Err(invalid("* must be the last segment"));
                }
                Segment::Rest
            } else if let Some(name) = part.strip_prefix(':') {
                if name.is_empty() || name == "*" {
                    return Err(invalid("a parameter needs a name"));
                }
                if parsed.contains(&Segment::Param(name.to_string())) {
                    return Err(invalid("repeated parameter"));
                }
                Segment::Param(name.to_string())
            } else if part.is_empty() {
                return Err(invalid("empty segment"));
            } else {
                Segment::Literal(part.to_string())
            };
            parsed.push(segment);
        }
        Ok(Pattern(parsed))
    }

    /// The parameters captured if `path` (without query) matches.
    pub fn matches(&self, path: &str) -> Option<BTreeMap<String, String>> {
        let parts = segments(path);
        let mut params = BTreeMap::new();
        for (index, segment) in self.0.iter().enumerate() {
            match segment {
                Segment::Rest => {
                    params.insert("*".to_string(), parts.get(index..)?.join("/"));
                    return Some(params);
                }
                Segment::Literal(literal) => {
                    if parts.get(index) != Some(&literal.as_str()) {
                        return None;
                    }
                }
                Segment::Param(name) => match parts.get(index) {
                    Some(value) if !value.is_empty() => {
                        params.insert(name.clone(), value.to_string());
                    }
                    _ => return None,
                },
            }
        }
        (parts.len() == self.0.len()).then_some(params)
    }
}

/// One route as `PUT .../routes` takes it and `routes.json` keeps it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteSpec {
    pub pattern: String,
    pub function: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RoutesFile {
    pub routes: Vec<RouteSpec>,
}

/// The routes of one project, in order.
#[derive(Debug)]
pub struct Routes(Vec<(Pattern, String)>);

impl Routes {
    pub fn parse(specs: &[RouteSpec]) -> Result<Routes, String> {
        let mut routes = Vec::with_capacity(specs.len());
        for spec in specs {
            check_name("function", &spec.function)?;
            routes.push((Pattern::parse(&spec.pattern)?, spec.function.clone()));
        }
        Ok(Routes(routes))
    }

    /// The function of the first route matching `path`, and its parameters.
    pub fn find(&self, path: &str) -> Option<(&str, BTreeMap<String, String>)> {
        self.0.iter().find_map(|(pattern, function)| {
            pattern
                .matches(path)
                .map(|params| (function.as_str(), params))
        })
    }
}

/// The routes of every project, loaded from and saved to `routes.json`.
pub struct RouteTable {
    data: PathBuf,
    projects: RwLock<HashMap<String, Arc<Routes>>>,
}

impl RouteTable {
    /// Loads the `routes.json` of every project under `data`.
    pub fn open(data: &Path) -> io::Result<RouteTable> {
        let table = RouteTable {
            data: data.to_path_buf(),
            projects: RwLock::default(),
        };
        let projects = data.join("projects");
        if !projects.is_dir() {
            return Ok(table);
        }
        for project in std::fs::read_dir(&projects)? {
            let project = project?.file_name().to_string_lossy().into_owned();
            let path = projects.join(&project).join("routes.json");
            let text = match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let invalid = |e: String| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{}: {e}", path.display()),
                )
            };
            let file: RoutesFile =
                serde_json::from_str(&text).map_err(|e| invalid(e.to_string()))?;
            let routes = Routes::parse(&file.routes).map_err(invalid)?;
            table
                .projects
                .write()
                .unwrap()
                .insert(project, Arc::new(routes));
        }
        Ok(table)
    }

    /// The routes of `project`, if it has any.
    pub fn get(&self, project: &str) -> Option<Arc<Routes>> {
        self.projects.read().unwrap().get(project).cloned()
    }

    /// Replaces the routes of `project`, on disk and then in memory.
    pub fn set(&self, project: &str, specs: Vec<RouteSpec>) -> Result<usize, String> {
        check_name("project", project)?;
        let routes = Routes::parse(&specs)?;
        let dir = self.data.join("projects").join(project);
        let text = serde_json::to_string_pretty(&RoutesFile { routes: specs })
            .map_err(|e| e.to_string())?;
        let write = || -> io::Result<()> {
            std::fs::create_dir_all(&dir)?;
            let staging = dir.join(".routes.json.tmp");
            std::fs::write(&staging, text)?;
            std::fs::rename(staging, dir.join("routes.json"))
        };
        write().map_err(|e| format!("write routes.json: {e}"))?;
        let count = routes.0.len();
        self.projects
            .write()
            .unwrap()
            .insert(project.to_string(), Arc::new(routes));
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> Option<BTreeMap<String, String>> {
        Some(
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        )
    }

    fn routes(pairs: &[(&str, &str)]) -> Routes {
        let specs: Vec<RouteSpec> = pairs
            .iter()
            .map(|(pattern, function)| RouteSpec {
                pattern: pattern.to_string(),
                function: function.to_string(),
            })
            .collect();
        Routes::parse(&specs).unwrap()
    }

    #[test]
    fn literals_match_exactly() {
        let hello = Pattern::parse("/hello").unwrap();
        assert_eq!(hello.matches("/hello"), params(&[]));
        assert_eq!(hello.matches("/hello/"), None);
        assert_eq!(hello.matches("/hello/x"), None);
        assert_eq!(hello.matches("/hell"), None);
        assert_eq!(Pattern::parse("/").unwrap().matches("/"), params(&[]));
    }

    #[test]
    fn params_capture_one_segment() {
        let short = Pattern::parse("/s/:code").unwrap();
        assert_eq!(short.matches("/s/abc"), params(&[("code", "abc")]));
        assert_eq!(short.matches("/s/"), None);
        assert_eq!(short.matches("/s"), None);
        assert_eq!(short.matches("/s/abc/def"), None);
        let two = Pattern::parse("/u/:id/posts/:post").unwrap();
        assert_eq!(
            two.matches("/u/7/posts/9"),
            params(&[("id", "7"), ("post", "9")])
        );
    }

    #[test]
    fn final_wildcard_takes_the_rest() {
        let api = Pattern::parse("/api/*").unwrap();
        assert_eq!(api.matches("/api/a/b"), params(&[("*", "a/b")]));
        assert_eq!(api.matches("/api/x"), params(&[("*", "x")]));
        assert_eq!(api.matches("/api"), params(&[("*", "")]));
        assert_eq!(api.matches("/apix/a"), None);
    }

    #[test]
    fn invalid_patterns_are_rejected() {
        for pattern in ["hello", "/a/*/b", "/:", "/a//b", "/:x/:x"] {
            assert!(Pattern::parse(pattern).is_err(), "{pattern}");
        }
    }

    #[test]
    fn first_matching_route_wins() {
        let table = routes(&[
            ("/api/special", "special"),
            ("/api/*", "api"),
            ("/:any", "any"),
        ]);
        assert_eq!(table.find("/api/special").unwrap().0, "special");
        assert_eq!(table.find("/api/other").unwrap().0, "api");
        assert_eq!(table.find("/api").unwrap().0, "api");
        assert_eq!(table.find("/hello").unwrap().0, "any");
        assert!(table.find("/a/b").is_none());
    }
}
