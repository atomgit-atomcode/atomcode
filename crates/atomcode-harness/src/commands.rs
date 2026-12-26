//! The command catalog (`docs/adr/0021` §10): what a person can run from a
//! front end against a session, or one agent in it.
//!
//! A row that has such a command registers it here when it mounts, and it is
//! gone when the row unloads — the same two halves a tool mount is. A front end
//! learns what is on offer from an agent's description and runs one with
//! `Invoke`. These are not tools: the model never sees them, and nothing but a
//! person's command runs them.

use std::sync::{Arc, RwLock};

use async_trait::async_trait;
use atomcode_kernel::agent::CommandDescription;
use atomcode_plexus::Context;

use crate::agent::Agent;

/// A validated command that opens one user turn. Preparation has no side effects.
pub struct PreparedCommandInput {
    pub text: String,
    pub context: (String, atomcode_kernel::session::InjectionOrigin),
    pub output: String,
}

impl PreparedCommandInput {
    pub fn send(
        self,
        agent: &Agent,
        images: Vec<atomcode_kernel::message::ImageContent>,
    ) -> String {
        agent.send_contextual(
            self.text,
            crate::agent::MessageOrigin::User,
            images,
            None,
            self.context,
        );
        self.output
    }
}

/// Presentation metadata supplied by the publisher of an external command.
#[derive(Clone, Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCommandMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accepts_attachments: Option<bool>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum CommandImageMediaType {
    #[serde(rename = "image/png")]
    Png,
    #[serde(rename = "image/jpeg")]
    Jpeg,
    #[serde(rename = "image/webp")]
    Webp,
    #[serde(rename = "image/gif")]
    Gif,
}

/// An inline image or a session-owned upload receipt submitted to an external command.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum CommandAttachment {
    Image {
        #[serde(rename = "mediaType")]
        media_type: CommandImageMediaType,
        data: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    File {
        #[serde(rename = "receiptId")]
        receipt_id: String,
    },
}

/// The execution receipt returned by the publisher after committing its command facts.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalCommandExecution {
    pub command_id: String,
    pub result: ExternalCommandResult,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ExternalCommandResult {
    Success {
        #[serde(skip_serializing_if = "Option::is_none")]
        text: Option<String>,
        #[serde(rename = "sourceEventSeq", skip_serializing_if = "Option::is_none")]
        source_event_seq: Option<u64>,
    },
    Error {
        text: String,
    },
}

impl ExternalCommandExecution {
    pub fn into_text(self) -> Result<String, String> {
        match self.result {
            ExternalCommandResult::Success { text, .. } => Ok(text.unwrap_or_default()),
            ExternalCommandResult::Error { text } => Err(text),
        }
    }
}

/// One command a row puts in the catalog.
#[async_trait]
pub trait CatalogCommand: Send + Sync {
    fn describe(&self) -> CommandDescription;

    /// Stable handle for frontends invoking a dynamically published text command.
    fn external_instance(&self) -> Option<String> {
        None
    }

    fn external_metadata(&self) -> ExternalCommandMetadata {
        ExternalCommandMetadata::default()
    }

    /// Whether it is on offer for `agent`: a command about team members is not
    /// offered for the lead.
    fn offered_for(&self, _agent: &Agent) -> bool {
        true
    }

    /// Run it against `agent`. What comes back is for a person to read; an
    /// `Err` says why nothing was done.
    async fn run(&self, agent: Arc<Agent>, args: &str) -> Result<String, String>;

    /// Run an external command and preserve the publisher's execution receipt.
    async fn run_external(
        &self,
        _agent: Arc<Agent>,
        _args: &str,
        _attachments: &[CommandAttachment],
    ) -> Result<ExternalCommandExecution, String> {
        Err("Command does not provide execution receipts".into())
    }

    /// Only prompt-producing commands opt in; other commands refuse attachments.
    fn prepare_input(
        &self,
        _agent: &Agent,
        _args: &str,
    ) -> Result<Option<PreparedCommandInput>, String> {
        Ok(None)
    }

    async fn run_with_images(
        &self,
        agent: Arc<Agent>,
        args: &str,
        images: Vec<atomcode_kernel::message::ImageContent>,
    ) -> Result<String, String> {
        if images.is_empty() {
            return self.run(agent, args).await;
        }
        let prepared = self
            .prepare_input(&agent, args)?
            .ok_or("This command does not accept images")?;
        Ok(prepared.send(&agent, images))
    }

    /// Whether this command was generated from what a person put on disk (a
    /// skill's SKILL.md), rather than named by a built-in row. Such a command
    /// **yields its name to a built-in** of the same name — a skill someone
    /// dropped in a directory must never take a built-in's name, and must never
    /// bring the whole tree down for it (`register`). Default `false`: a row
    /// naming its own command owns that name.
    fn is_skill(&self) -> bool {
        false
    }

    /// Source ownership for commands generated from a live skill registry.
    /// Name priority (`is_skill`) alone does not identify their lifecycle owner.
    fn skill_registry(&self) -> Option<&Arc<atomcode_capabilities::skills::SkillRegistry>> {
        None
    }

    /// The template file this command was generated from, when it was.
    fn prompt_file(&self) -> Option<&std::path::Path> {
        None
    }
}

/// A live source of commands whose definitions depend on the receiving agent.
pub trait ScopedCommands: Send + Sync {
    fn commands_for(&self, agent: &Agent) -> Vec<Arc<dyn CatalogCommand>>;
}

/// Every command registered, by name. Two **built-in** rows claiming one name
/// is refused at mount: a person would get whichever registered first and
/// nothing would say so. A **skill** from disk (`is_skill`) never wins a name a
/// built-in holds — it yields, so no file someone dropped in a directory can
/// take a built-in's command or break the mount over it, whatever order the two
/// happen to register in.
#[derive(Default)]
pub struct CommandCatalog {
    commands: RwLock<Vec<Arc<dyn CatalogCommand>>>,
    scoped: RwLock<Vec<std::sync::Weak<dyn ScopedCommands>>>,
}

impl CommandCatalog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&self, command: Arc<dyn CatalogCommand>) -> Result<(), String> {
        let name = command.describe().name;
        let mut commands = self.commands.write().expect("commands poisoned");
        if let Some(pos) = commands.iter().position(|c| c.describe().name == name) {
            let existing_is_skill = commands[pos].is_skill();
            // A built-in takes the name from a skill that got there first — the
            // skill is still reachable through `use_skill`, it just is not this
            // slash command. This is what keeps a skill named `memory` (or
            // `compact`, `todo`, …) from failing the whole assembly, no matter
            // whether the skill row or the built-in row applied first.
            if existing_is_skill && !command.is_skill() {
                commands[pos] = command;
                return Ok(());
            }
            // A skill yields to whatever holds the name (built-in or another
            // skill): keep what is there, drop this one, never error.
            if command.is_skill() {
                return Ok(());
            }
            // Two built-in rows on one name is a real bug, refused as before.
            return Err(format!(
                "two rows register the command `{name}`; disable one"
            ));
        }
        commands.push(command);
        Ok(())
    }

    /// Remove every command of `name`, by name.
    ///
    /// **Not for a row's unmount cleanup** — use [`remove_exact`] there. Removing
    /// by name would take a built-in that had evicted a same-named skill along
    /// with the skill row it belonged to (see [`register`]). By-name removal is
    /// for a caller that means "drop whatever holds this name", not "drop the one
    /// thing I registered".
    ///
    /// [`remove_exact`]: Self::remove_exact
    /// [`register`]: Self::register
    pub fn unregister(&self, name: &str) {
        self.commands
            .write()
            .expect("commands poisoned")
            .retain(|c| c.describe().name != name);
    }

    /// Remove only templates owned by the registry being reloaded or unmounted.
    pub fn remove_skill_commands(
        &self,
        registry: &Arc<atomcode_capabilities::skills::SkillRegistry>,
    ) {
        self.commands
            .write()
            .expect("commands poisoned")
            .retain(|command| {
                command
                    .skill_registry()
                    .is_none_or(|owner| !Arc::ptr_eq(owner, registry))
            });
    }

    /// Remove exactly the command that was registered, by identity — not by
    /// name. The removal a row files on mount uses this so that a skill whose
    /// name a built-in later took (see [`register`]) does not, on the skill
    /// row's unload, take the built-in's command with it: `unregister` is by
    /// name and would.
    ///
    /// [`register`]: Self::register
    pub fn remove_exact(&self, command: &Arc<dyn CatalogCommand>) {
        self.commands
            .write()
            .expect("commands poisoned")
            .retain(|c| !Arc::ptr_eq(c, command));
    }

    /// Whether a command of this name is registered — for a row that generates
    /// commands from what it finds on disk and must not take a name that is
    /// already somebody's.
    /// The template file behind `name`, or `None` when nothing or a built-in
    /// holds that name.
    pub fn prompt_file(&self, name: &str) -> Option<std::path::PathBuf> {
        self.commands
            .read()
            .expect("commands poisoned")
            .iter()
            .find(|c| c.describe().name == name)?
            .prompt_file()
            .map(Into::into)
    }

    pub fn has(&self, name: &str) -> bool {
        self.commands
            .read()
            .expect("commands poisoned")
            .iter()
            .any(|c| c.describe().name == name)
    }

    pub fn add_scoped_source(&self, source: Arc<dyn ScopedCommands>) {
        let mut sources = self.scoped.write().expect("command sources poisoned");
        sources.retain(|s| s.strong_count() > 0);
        sources.push(Arc::downgrade(&source));
    }

    fn scoped_for(&self, agent: &Agent) -> Vec<Arc<dyn CatalogCommand>> {
        self.scoped
            .read()
            .expect("command sources poisoned")
            .iter()
            .filter_map(std::sync::Weak::upgrade)
            .flat_map(|s| s.commands_for(agent))
            .collect()
    }

    pub fn external_for(&self, agent: &Agent) -> Vec<Arc<dyn CatalogCommand>> {
        let mut reserved: std::collections::HashSet<_> = self
            .commands
            .read()
            .expect("commands poisoned")
            .iter()
            .map(|c| c.describe().name)
            .collect();
        self.scoped_for(agent)
            .into_iter()
            .filter(|c| {
                c.offered_for(agent)
                    && reserved.insert(c.describe().name)
                    && c.external_instance().is_some()
            })
            .collect()
    }

    /// What is on offer for this agent. Native names stay reserved even if a
    /// local command with that name isn't offered to this particular agent.
    pub fn offered_for(&self, agent: &Agent) -> Vec<CommandDescription> {
        let commands = self.commands.read().expect("commands poisoned");
        let mut names = std::collections::HashSet::new();
        let mut offered = Vec::new();
        for c in commands.iter() {
            let d = c.describe();
            names.insert(d.name.clone());
            if c.offered_for(agent) {
                offered.push(d);
            }
        }
        drop(commands);
        for c in self.scoped_for(agent) {
            let d = c.describe();
            if names.insert(d.name.clone()) {
                offered.push(d);
            }
        }
        offered.sort_by(|a, b| a.name.cmp(&b.name));
        offered
    }

    pub fn find(&self, name: &str, agent: &Agent) -> Option<Arc<dyn CatalogCommand>> {
        if let Some(c) = self
            .commands
            .read()
            .expect("commands poisoned")
            .iter()
            .find(|c| c.describe().name == name)
        {
            return c.offered_for(agent).then(|| c.clone());
        }
        self.scoped_for(agent)
            .into_iter()
            .find(|c| c.describe().name == name)
    }
}

/// Register `command` and file its removal with the row mounting it.
///
/// The removal is by identity ([`CommandCatalog::remove_exact`]), not by name:
/// a skill whose name a built-in later took must not, when its row unloads,
/// remove the built-in's command in its place.
pub fn register(ctx: &Context, command: Arc<dyn CatalogCommand>) -> Result<(), String> {
    let catalog = ctx
        .require::<crate::seams::CommandsSvc>()
        .map_err(|e| e.to_string())?;
    catalog.register(command.clone())?;
    let _ = ctx.effect(move || catalog.remove_exact(&command));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomcode_kernel::agent::CommandTarget;

    struct Named(&'static str);

    #[async_trait]
    impl CatalogCommand for Named {
        fn describe(&self) -> CommandDescription {
            CommandDescription {
                name: self.0.into(),
                usage: None,
                summary: String::new(),
                target: CommandTarget::Session,
                ..Default::default()
            }
        }
        async fn run(&self, _agent: Arc<Agent>, _args: &str) -> Result<String, String> {
            Ok(String::new())
        }
    }

    /// A command generated from a skill on disk — yields its name to a built-in.
    struct Skilled(&'static str);

    #[async_trait]
    impl CatalogCommand for Skilled {
        fn describe(&self) -> CommandDescription {
            CommandDescription {
                name: self.0.into(),
                usage: None,
                summary: String::new(),
                target: CommandTarget::Session,
                ..Default::default()
            }
        }
        async fn run(&self, _agent: Arc<Agent>, _args: &str) -> Result<String, String> {
            Ok(String::new())
        }
        fn is_skill(&self) -> bool {
            true
        }
    }

    struct OwnedSkill {
        name: &'static str,
        registry: Arc<atomcode_capabilities::skills::SkillRegistry>,
    }

    #[async_trait]
    impl CatalogCommand for OwnedSkill {
        fn describe(&self) -> CommandDescription {
            Named(self.name).describe()
        }
        async fn run(&self, _agent: Arc<Agent>, _args: &str) -> Result<String, String> {
            Ok(String::new())
        }
        fn is_skill(&self) -> bool {
            true
        }
        fn skill_registry(&self) -> Option<&Arc<atomcode_capabilities::skills::SkillRegistry>> {
            Some(&self.registry)
        }
    }

    #[test]
    fn refreshing_one_registry_keeps_other_sources_and_builtins() {
        let catalog = CommandCatalog::new();
        let ours = Arc::new(atomcode_capabilities::skills::SkillRegistry::new());
        let other = Arc::new(atomcode_capabilities::skills::SkillRegistry::new());
        catalog
            .register(Arc::new(OwnedSkill {
                name: "ours",
                registry: ours.clone(),
            }))
            .unwrap();
        catalog
            .register(Arc::new(OwnedSkill {
                name: "other",
                registry: other,
            }))
            .unwrap();
        catalog.register(Arc::new(Skilled("unowned"))).unwrap();
        catalog.register(Arc::new(Named("builtin"))).unwrap();
        catalog.remove_skill_commands(&ours);
        assert!(!catalog.has("ours"));
        for kept in ["other", "unowned", "builtin"] {
            assert!(catalog.has(kept), "refresh removed another source: {kept}");
        }
    }

    impl CommandCatalog {
        /// `Some(is_skill)` for the command holding `name`, for tests to see
        /// which of a built-in / skill won the name.
        fn kind_of(&self, name: &str) -> Option<bool> {
            self.commands
                .read()
                .unwrap()
                .iter()
                .find(|c| c.describe().name == name)
                .map(|c| c.is_skill())
        }
    }

    /// Two rows claiming one name is refused, not settled by mount order.
    #[test]
    fn a_name_is_registered_once() {
        let catalog = CommandCatalog::new();
        catalog.register(Arc::new(Named("stop"))).unwrap();
        let second = catalog.register(Arc::new(Named("stop")));
        assert!(
            second.as_ref().is_err_and(|e| e.contains("`stop`")),
            "{second:?}"
        );
        catalog.register(Arc::new(Named("halt"))).unwrap();
        catalog.unregister("stop");
        catalog.register(Arc::new(Named("stop"))).unwrap();
    }

    /// A skill named like a built-in yields to it — either registration order —
    /// so a skill someone installed can never take a built-in command or break
    /// the mount. This is the `/memory`-vs-`memory`-skill failure, generalised.
    #[test]
    fn a_skill_yields_its_name_to_a_builtin_either_order() {
        // Skill first (the real failure: skills register before the memory row).
        let catalog = CommandCatalog::new();
        catalog.register(Arc::new(Skilled("memory"))).unwrap();
        catalog
            .register(Arc::new(Named("memory")))
            .expect("the built-in takes the name from the skill, not an error");
        assert_eq!(
            catalog.kind_of("memory"),
            Some(false),
            "the built-in holds it"
        );

        // Built-in first: the skill yields, no error, the built-in stays.
        let catalog = CommandCatalog::new();
        catalog.register(Arc::new(Named("memory"))).unwrap();
        catalog
            .register(Arc::new(Skilled("memory")))
            .expect("the skill yields rather than erroring");
        assert_eq!(
            catalog.kind_of("memory"),
            Some(false),
            "the built-in still holds it"
        );
    }

    /// Two skills that resolve to one name: the first keeps it, the second
    /// yields — never an error, so two installed skills sharing a bare name do
    /// not break the mount either.
    #[test]
    fn two_skills_of_one_name_keep_the_first() {
        let catalog = CommandCatalog::new();
        catalog.register(Arc::new(Skilled("init"))).unwrap();
        catalog
            .register(Arc::new(Skilled("init")))
            .expect("the second skill yields, not an error");
        assert_eq!(
            catalog.kind_of("init"),
            Some(true),
            "a skill still holds it"
        );
        assert_eq!(
            catalog.commands.read().unwrap().len(),
            1,
            "only the first skill is kept"
        );
    }

    /// Removing the skill row must not take the built-in that replaced it: the
    /// row files its removal by identity, so a no-longer-registered skill's
    /// unload is a no-op on the built-in now holding the name.
    #[test]
    fn evicting_a_skill_then_unloading_it_leaves_the_builtin() {
        let catalog = CommandCatalog::new();
        let skill: Arc<dyn CatalogCommand> = Arc::new(Skilled("memory"));
        catalog.register(skill.clone()).unwrap();
        catalog.register(Arc::new(Named("memory"))).unwrap(); // built-in evicts the skill
                                                              // The skill's row unloads — its removal is by identity (`remove_exact`).
        catalog.remove_exact(&skill);
        assert_eq!(
            catalog.kind_of("memory"),
            Some(false),
            "the built-in survives the skill row's unload"
        );
    }
}
