use super::{SessionError, SessionManager, clear_live_selections, config, set_state};
use zaino_protocol::{SessionDto, SessionStateKind};

impl SessionManager {
    /// Archives a Session and kills + reaps its agent subprocess.
    pub(crate) async fn archive(&self, session_id: &str) -> Result<SessionDto, SessionError> {
        self.wait_loaded().await?;
        let _tree = self.tree.lock().await;
        let tree = self.session_tree(session_id).await;
        self.archive_tree_inner(session_id, &tree, false, true)
            .await
    }

    pub(super) async fn archive_tree_inner(
        &self,
        session_id: &str,
        tree: &[String],
        lifecycles_locked: bool,
        notify_triggers: bool,
    ) -> Result<SessionDto, SessionError> {
        // Stop descendants first. A cleanup error must not leave siblings live.
        let mut failure = None;
        for id in tree.iter().skip(1).rev() {
            if let Err(error) = self
                .archive_one(id, lifecycles_locked, notify_triggers)
                .await
            {
                failure = Some(error);
            }
        }
        let dto = self
            .archive_one(session_id, lifecycles_locked, notify_triggers)
            .await?;
        failure.map_or(Ok(dto), Err)
    }

    async fn archive_one(
        &self,
        session_id: &str,
        lifecycle_locked: bool,
        notify_triggers: bool,
    ) -> Result<SessionDto, SessionError> {
        let entry = self.lookup(session_id).await?;
        // The archive appends an event, so the log must be readable or damaged.
        match self.loaded(&entry).await {
            Ok(_) | Err(SessionError::DamagedHistory { .. }) => {}
            Err(error) => return Err(error),
        }
        entry.cancel.cancel();
        let _lifecycle = if lifecycle_locked {
            None
        } else {
            Some(entry.lifecycle.lock().await)
        };
        let config_dir = self
            .store
            .config_dir(session_id)
            .map_err(|error| SessionError::Config(error.into()))?;
        let acp_to_kill = {
            let mut guard = entry.record.lock().await;
            guard.archiving = true;
            guard.dto.archived = true;
            guard.queue.clear();
            self.ticket_bindings_changed.notify_one();
            guard.cancel_open_permissions();
            guard.active_turn = None;
            clear_live_selections(&mut guard, &self.notifications);
            (guard.acp.take(), guard.relay.take())
        };

        let ended = if notify_triggers {
            self.end_triggers(session_id).await
        } else {
            Ok(())
        };
        if let Some(acp) = acp_to_kill.0 {
            acp.kill_and_reap().await;
        }
        // Finish relaying before the config directory is removed.
        if let Some(relay) = acp_to_kill.1 {
            relay.stop().await;
        }

        let paths = self.paths.clone();
        let attachments = entry.attachments.lock().await.take();
        let removed = tokio::task::spawn_blocking(move || {
            let config = config::archive(&paths, &config_dir);
            if let Some(dir) = attachments {
                dir.root.close()?;
            }
            config
        })
        .await;
        // A damaged log must not stop an archive. Only the metadata changes then.
        let mut guard = self.load(&entry).await;
        set_state(
            &mut guard,
            &self.notifications,
            SessionStateKind::Idle,
            Some("archived".to_owned()),
            None,
        );
        self.result_ready.notify_one();
        removed
            .map_err(|error| SessionError::Config(error.into()))?
            .map_err(SessionError::Config)?;
        ended.map_err(SessionError::Config)?;
        Ok(guard.presented())
    }
}
