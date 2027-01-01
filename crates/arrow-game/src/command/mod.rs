//! Hierarchical, single-source registration of the N2 command plans.
mod spec;
use crate::change::{PlannedTx, Reject, RejectCode};
use crate::types::PlayerId;
use spec::command_groups;
pub use spec::{
    CommandDrop, CommandFeedback, CommandInput, CommandPlan, CommandResolver, CommandSpec,
};

command_groups! { player, world }

fn registrations() -> impl Iterator<Item = &'static spec::CommandRegistration> {
    GROUPS.iter().flat_map(|group| group.iter())
}

pub fn command_specs() -> impl Iterator<Item = &'static CommandSpec> {
    registrations().map(|entry| &entry.spec)
}

fn lookup_registration(name: &str) -> Option<&'static spec::CommandRegistration> {
    registrations().find(|entry| entry.spec.name == name || entry.spec.aliases.contains(&name))
}

pub fn lookup(name: &str) -> Option<&'static CommandSpec> {
    lookup_registration(name).map(|entry| &entry.spec)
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
    dispatch_with_feedback(issuer, line, resolver).map(|plan| plan.tx)
}

/// Use the same registry and permission check for planning and feedback.
/// A command's optional pure formatter runs only after planning succeeds.
pub fn dispatch_with_feedback(
    issuer: Option<PlayerId>,
    line: &str,
    resolver: &dyn CommandResolver,
) -> Result<CommandPlan, Reject> {
    let line = line.trim();
    let mut tokens = line.strip_prefix('/').unwrap_or(line).split_whitespace();
    let entry = tokens
        .next()
        .and_then(lookup_registration)
        .ok_or_else(|| Reject::new(RejectCode::InvalidInput, "Unknown or missing command", None))?;
    if !resolver.has_permission(issuer, entry.spec.permission) {
        return Err(Reject::new(
            RejectCode::PermissionDenied,
            "Command permission denied",
            None,
        ));
    }
    let args: Vec<_> = tokens.collect();
    let input = CommandInput {
        issuer,
        args: &args,
    };
    let tx = (entry.spec.execute)(&input, resolver)?;
    let feedback = entry
        .feedback
        .map_or_else(CommandFeedback::default, |format| {
            format(&input, resolver, &tx)
        });
    Ok(CommandPlan { tx, feedback })
}

#[cfg(test)]
mod tests;
