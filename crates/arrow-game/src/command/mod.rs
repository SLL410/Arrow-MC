//! Hierarchical, single-source registration of the N2 command plans.
mod spec;
pub use spec::{CommandDrop, CommandInput, CommandResolver, CommandSpec};
use crate::change::{PlannedTx, Reject, RejectCode};
use crate::types::PlayerId;
use spec::command_groups;

command_groups! { player, world }

pub fn command_specs() -> impl Iterator<Item = &'static CommandSpec> {
    GROUPS.iter().flat_map(|group| group.iter())
}

pub fn lookup(name: &str) -> Option<&'static CommandSpec> {
    command_specs().find(|spec| spec.name == name || spec.aliases.contains(&name))
}

pub fn help<'a>(
    issuer: Option<PlayerId>,
    resolver: &'a dyn CommandResolver,
) -> impl Iterator<Item = &'static CommandSpec> + 'a {
    command_specs().filter(move |spec| resolver.has_permission(issuer, spec.permission))
}

/// Parse a command line and produce a transaction, not a success receipt.
pub fn dispatch(
    issuer: Option<PlayerId>,
    line: &str,
    resolver: &dyn CommandResolver,
) -> Result<PlannedTx, Reject> {
    let line = line.trim();
    let mut tokens = line.strip_prefix('/').unwrap_or(line).split_whitespace();
    let spec = tokens.next().and_then(lookup).ok_or_else(|| {
        Reject::new(RejectCode::InvalidInput, "Unknown or missing command", None)
    })?;
    if !resolver.has_permission(issuer, spec.permission) {
        return Err(Reject::new(RejectCode::PermissionDenied, "Command permission denied", None));
    }
    let args: Vec<_> = tokens.collect();
    (spec.execute)(&CommandInput { issuer, args: &args }, resolver)
}

#[cfg(test)]
mod tests;
