//! What the agent may do with each operation of the API. The AI reads logs, commit messages and pages written by
//! strangers, who can try to give it orders, so this does not depend on the AI:
//! - read: runs at once.
//! - ask: runs after the person allows that exact call. Every operation that is not a GET.
//! - deny: never, whatever the person or the AI says: secrets, whole files, live shells, and what would let the agent
//!   act without the person.
//!
//! data/ai/policy.json sorts them. One that is not in it is denied, and the test fails until it is.

use std::{collections::HashMap, sync::LazyLock};

use serde_json::Value;

use crate::api::router::Operation;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    Read,
    Ask,
    Deny,
}

static ALL: LazyLock<HashMap<String, Policy>> = LazyLock::new(|| {
    let lists: HashMap<String, Vec<String>> = serde_json::from_str(include_str!("../../data/ai/policy.json")).expect("the file is JSON");
    let kinds = [("read", Policy::Read), ("ask", Policy::Ask), ("deny", Policy::Deny)];
    kinds.into_iter().flat_map(|(name, p)| lists[name].iter().map(move |o| (o.clone(), p))).collect()
});

pub fn policy_of(o: &Operation) -> Policy {
    ALL.get(&format!("{} {}", o.method, o.path)).copied().unwrap_or(Policy::Deny)
}

/// The dashboard asks the account's password for these: the agent is no way around it.
pub fn needs_password(o: &Operation) -> bool {
    o.method == "DELETE"
        && matches!(
            o.path.as_str(),
            "/services/{serviceId}"
                | "/projects/{projectId}"
                | "/environments/{environmentId}"
                | "/servers/{serverId}"
                | "/kept-data/{kind}/{keptId}"
                | "/environments/{environmentId}/stacks/{name}"
        )
}

/// Something is lost for good: the card is red.
pub fn is_dangerous(o: &Operation, body: &Value) -> bool {
    o.method == "DELETE" || ["/restore", "/reset", "/import", "/cleanup", "/changes", "/promote"].iter().any(|e| o.path.ends_with(e)) || body["op"] == "delete"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::router::operations;

    #[test]
    fn every_operation_is_sorted() {
        for o in operations() {
            let key = format!("{} {}", o.method, o.path);
            let p = ALL.get(&key).unwrap_or_else(|| panic!("{key} is not in data/ai/policy.json"));
            assert!(*p != Policy::Read || o.method == "GET", "{key} changes something");
            // The agent never has this right, whatever the person's role.
            assert!(*p == Policy::Deny || !o.needs.iter().any(|n| n == "variables.view-secrets"), "{key} shows secrets");
            assert!(*p == Policy::Deny || (!o.is_file && !o.path.contains("/terminal")), "{key} is a file or a shell");
        }
        assert_eq!(ALL.len(), operations().len());
    }
}
