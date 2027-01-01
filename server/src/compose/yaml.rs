//! Compose files as Docker Compose reads them: aliases and merge keys (`<<: *anchor`) resolved.
//!
//! The rules in `security` decide on what this returns, so anything it cannot be sure about is an
//! error, never a guess: a tag beyond the plain types (it can hide a value from the rules), a key
//! given twice, a second document, or a file that grows out of all proportion through its aliases.

use std::rc::Rc;

use saphyr::Scalar;
use saphyr_parser::{Event, Parser, ScalarStyle, Tag};
use serde_json::{Map, Value};

#[derive(Debug, PartialEq, thiserror::Error)]
pub enum Unreadable {
    #[error("the YAML tag \"{0}\" is not allowed")]
    Tag(String),
    #[error("the compose file is not valid YAML")]
    Invalid,
}

/// Values a file may hold once its aliases are filled in.
const MAX_VALUES: usize = 200_000;
const MAX_DEPTH: usize = 100;

enum Node {
    Scalar(Value),
    /// A plain `<<`, which merges when it is a key.
    Merge,
    Sequence(Vec<Rc<Node>>),
    Mapping(Vec<(Rc<Node>, Rc<Node>)>),
}

/// The file's mapping; empty for an empty file.
pub fn parse(content: &str) -> Result<Map<String, Value>, Unreadable> {
    read(content, true)
}

/// The same for showing what is in a file, never for judging it: any tag is fine (`!reset`, `!override`).
pub fn parse_any(content: &str) -> Result<Map<String, Value>, Unreadable> {
    read(content, false)
}

/// Why a file cannot be read, with its place; None when it can.
pub fn problem(content: &str) -> Option<String> {
    let broken = Parser::new_from_str(content).find_map(Result::err).map(|e| e.to_string());
    broken.or_else(|| parse_any(content).err().map(|_| "it has to be a list of names with values, like services:".into()))
}

fn read(content: &str, strict: bool) -> Result<Map<String, Value>, Unreadable> {
    let root = Loader { strict, ..Loader::default() }.load(content)?;
    let mut left = MAX_VALUES;
    match root.map(|node| resolve(&node, &mut left)).transpose()? {
        None | Some(Value::Null) => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map),
        Some(_) => Err(Unreadable::Invalid),
    }
}

#[derive(Default)]
struct Loader {
    /// Refuse unusual tags.
    strict: bool,
    anchors: std::collections::HashMap<usize, Rc<Node>>,
    open: Vec<Open>,
    root: Option<Rc<Node>>,
}

/// A collection whose end was not read yet.
struct Open {
    anchor: usize,
    items: Vec<Rc<Node>>,
    mapping: bool,
}

impl Loader {
    fn load(mut self, content: &str) -> Result<Option<Rc<Node>>, Unreadable> {
        // The whole file is read before it is judged: an unusual tag anywhere is named, also in a file with other errors.
        let mut invalid = false;
        let mut documents = 0;
        for event in Parser::new_from_str(content) {
            let Ok((event, _)) = event else {
                invalid = true;
                break;
            };
            match event {
                Event::DocumentStart(_) => {
                    documents += 1;
                    invalid |= documents > 1;
                }
                Event::Scalar(text, style, anchor, tag) => {
                    self.check(tag.as_deref())?;
                    // Whatever plain tag it has: a merge the rules do not see would hide what it brings.
                    let node = if style == ScalarStyle::Plain && text == "<<" {
                        Node::Merge
                    } else {
                        let value = Scalar::parse_from_cow_and_metadata(text.clone(), style, tag.as_ref());
                        // A plain tag that does not fit its text (`!!int host`): the text, which the rules then judge.
                        Node::Scalar(value.map_or_else(|| Value::String(text.into_owned()), json))
                    };
                    self.add(anchor, node);
                }
                Event::Alias(id) => match self.anchors.get(&id).cloned() {
                    // An alias of `<<` is text, not a merge.
                    Some(node) if matches!(*node, Node::Merge) => self.put(Rc::new(Node::Scalar("<<".into()))),
                    Some(node) => self.put(node),
                    None => invalid = true,
                },
                Event::SequenceStart(anchor, tag) => {
                    self.check(tag.as_deref())?;
                    self.open.push(Open { anchor, items: Vec::new(), mapping: false });
                }
                Event::MappingStart(anchor, tag) => {
                    self.check(tag.as_deref())?;
                    self.open.push(Open { anchor, items: Vec::new(), mapping: true });
                }
                Event::SequenceEnd | Event::MappingEnd => {
                    let Some(open) = self.open.pop() else { return Err(Unreadable::Invalid) };
                    let node = if open.mapping {
                        let mut items = open.items.into_iter();
                        Node::Mapping(std::iter::from_fn(|| Some((items.next()?, items.next()?))).collect())
                    } else {
                        Node::Sequence(open.items)
                    };
                    self.add(open.anchor, node);
                }
                Event::Nothing | Event::StreamStart | Event::StreamEnd | Event::DocumentEnd => {}
            }
            invalid |= self.open.len() > MAX_DEPTH;
            if invalid && self.open.len() > MAX_DEPTH {
                break;
            }
        }
        if invalid { Err(Unreadable::Invalid) } else { Ok(self.root) }
    }

    fn check(&self, tag: Option<&Tag>) -> Result<(), Unreadable> {
        if self.strict { check(tag) } else { Ok(()) }
    }

    fn add(&mut self, anchor: usize, node: Node) {
        let node = Rc::new(node);
        if anchor > 0 {
            self.anchors.insert(anchor, node.clone());
        }
        self.put(node);
    }

    fn put(&mut self, node: Rc<Node>) {
        match self.open.last_mut() {
            Some(open) => open.items.push(node),
            None => self.root = Some(node),
        }
    }
}

/// Refuses a tag beyond the plain YAML types: `!!binary aG9zdA==` is "host" to Docker Compose.
fn check(tag: Option<&Tag>) -> Result<(), Unreadable> {
    const CORE: &str = "tag:yaml.org,2002:";
    let Some(tag) = tag else { return Ok(()) };
    let full = format!("{}{}", tag.handle, tag.suffix);
    match full.strip_prefix(CORE) {
        Some("str" | "int" | "float" | "bool" | "null" | "map" | "seq" | "merge") => Ok(()),
        Some(other) => Err(Unreadable::Tag(format!("!!{other}"))),
        None => Err(Unreadable::Tag(full)),
    }
}

fn json(scalar: Scalar<'_>) -> Value {
    match scalar {
        Scalar::Null => Value::Null,
        Scalar::Boolean(b) => b.into(),
        Scalar::Integer(n) => n.into(),
        Scalar::FloatingPoint(n) => serde_json::Number::from_f64(*n).map_or_else(|| Value::String(n.to_string()), Value::Number),
        Scalar::String(s) => Value::String(s.into_owned()),
    }
}

fn resolve(node: &Node, left: &mut usize) -> Result<Value, Unreadable> {
    *left = left.checked_sub(1).ok_or(Unreadable::Invalid)?;
    Ok(match node {
        Node::Scalar(v) => v.clone(),
        Node::Merge => "<<".into(),
        Node::Sequence(items) => items.iter().map(|n| resolve(n, left)).collect::<Result<_, _>>()?,
        Node::Mapping(pairs) => {
            let mut map = Map::new();
            // Keys written here win over merged ones, whichever comes first.
            let mut own = std::collections::HashSet::new();
            for (key, value) in pairs {
                if let Node::Merge = **key {
                    for source in merged(value)? {
                        let Value::Object(source) = resolve(source, left)? else { return Err(Unreadable::Invalid) };
                        for (k, v) in source {
                            map.entry(k).or_insert(v);
                        }
                    }
                    continue;
                }
                let key = text(&resolve(key, left)?).ok_or(Unreadable::Invalid)?;
                if !own.insert(key.clone()) {
                    return Err(Unreadable::Invalid);
                }
                map.insert(key, resolve(value, left)?);
            }
            Value::Object(map)
        }
    })
}

/// What `<<` merges: a mapping, or a list of them.
fn merged(value: &Rc<Node>) -> Result<Vec<&Rc<Node>>, Unreadable> {
    match &**value {
        Node::Mapping(_) => Ok(vec![value]),
        Node::Sequence(items) => Ok(items.iter().collect()),
        _ => Err(Unreadable::Invalid),
    }
}

/// A key as the name it has in JSON. Mappings and lists are no names.
fn text(key: &Value) -> Option<String> {
    match key {
        Value::String(s) => Some(s.clone()),
        Value::Null => Some(String::new()),
        Value::Bool(_) | Value::Number(_) => Some(key.to_string()),
        _ => None,
    }
}
