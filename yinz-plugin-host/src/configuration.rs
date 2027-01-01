use super::{
    load_notification_policy, runner_registry, ClientId, Event, HookPoint, Keybinds, PluginAliases,
    PluginInstruction, PluginThread,
};
use std::path::PathBuf;
use yinz_runtime::errors::prelude::*;

impl PluginThread<'_> {
    pub(super) fn replace_plugin_runners(&mut self, table: yinz_config::config::PluginRunners) {
        self.plugin_bridge
            .replace_registry(runner_registry::RunnerRegistry(
                table,
                self.server_environment,
            ));
    }

    pub(super) fn config_written(&mut self, client: ClientId) {
        if client == ClientId::NONE || self.bus.senders.session.owns_attachment(client) {
            self.notify_config_written();
        }
    }

    fn notify_config_written(&mut self) {
        #[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
        crate::plugin_tests::runner_probe::WRITES
            .set(crate::plugin_tests::runner_probe::WRITES.get() + 1);
        self.plugin_bridge
            .update_plugins(
                vec![(None, None, Event::ConfigWasWrittenToDisk)],
                self.shutdown_send.clone(),
            )
            .non_fatal();
    }

    pub(super) fn update_keybinds(&mut self, client_id: ClientId, keybinds: Keybinds) {
        if client_id == ClientId::NONE || self.bus.senders.session.owns_attachment(client_id) {
            self.plugin_bridge
                .update_keybinds(client_id, Some(keybinds))
                .non_fatal();
        }
    }

    pub(super) fn reconfigure(&mut self, instruction: PluginInstruction) {
        let PluginInstruction::Reconfigure {
            plugin_aliases: new_aliases,
            client_id,
            keybinds,
            default_mode,
            default_shell,
            layout_dir,
            user_plugin_dir,
            site_plugin_dir,
            hooks: new_hooks,
            context_menu: new_context_menu,
            was_written_to_disk,
        } = instruction
        else {
            unreachable!("dispatch only passes Reconfigure")
        };
        if client_id != ClientId::NONE && !self.bus.senders.session.owns_attachment(client_id) {
            return;
        }
        // Wholesale rather than merged: `Hooks` and `ContextMenu` are both "what the
        // configuration says", and the config layer has already done the merging. A hook
        // bound here that is not loaded is not a problem - `run_hook` loads on demand, and
        // `request_context_menu` answers that one click from the configuration while it
        // starts.
        let notification_binding_changed = self.hooks.get(HookPoint::Notification)
            != new_hooks.get(HookPoint::Notification)
            || self.plugin_aliases != new_aliases;
        self.plugin_aliases = new_aliases;
        self.plugin_bridge.set_log_selection(
            &self.plugin_aliases,
            user_plugin_dir.clone(),
            site_plugin_dir,
        );
        self.plugin_bridge
            .reconfigure(
                client_id,
                keybinds,
                default_mode,
                default_shell,
                layout_dir,
                user_plugin_dir,
            )
            .non_fatal();
        self.plugin_bridge
            .publish_plugin_search_directories()
            .non_fatal();
        if notification_binding_changed
            && (self.hooks.get(HookPoint::Notification).is_some()
                || new_hooks.get(HookPoint::Notification).is_some())
        {
            if let Some(plugin_id) = self.notification_policy.take() {
                self.plugin_bridge.unload_plugin(plugin_id).non_fatal();
            }
            self.notification_policy = load_notification_policy(
                &new_hooks,
                client_id,
                &mut self.plugin_bridge,
                &self.bus,
                &self.plugin_aliases,
            );
        }
        self.hooks = new_hooks;
        self.context_menu = new_context_menu;
        // reconfigure resends InitialKeybinds; the screen also sends ModeUpdate.
        if was_written_to_disk {
            self.notify_config_written();
        }
    }

    pub(super) fn failed_to_write_config(
        &mut self,
        file_path: Option<PathBuf>,
        reason: Option<String>,
    ) {
        let updates = vec![(
            None,
            None,
            Event::FailedToWriteConfigToDisk {
                file_path: file_path.map(|f| f.display().to_string()),
                reason,
            },
        )];
        self.plugin_bridge
            .update_plugins(updates, self.shutdown_send.clone())
            .non_fatal();
    }

    pub(super) fn detect_plugin_config_changes(
        &mut self,
        new_plugins: &PluginAliases,
    ) -> Result<()> {
        self.plugin_bridge
            .detect_and_notify_plugin_config_changes(new_plugins, self.shutdown_send.clone())
    }
}
