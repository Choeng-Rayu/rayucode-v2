use super::*;

#[tokio::test]
async fn notify_auth_changed_for_rayu_scopes_refreshes_strictly_to_calling_product_sec6() {
    struct ProductScopedRefreshProvider {
        product: StdMutex<rayucode_core::product::Product>,
        refreshes: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Provider for ProductScopedRefreshProvider {
        async fn complete(
            &self,
            _: &[Message],
            _: &[ToolDefinition],
            _: &str,
            _: Option<&str>,
        ) -> anyhow::Result<EventStream> {
            anyhow::bail!("unused")
        }

        fn name(&self) -> &str {
            "rayu"
        }

        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self {
                product: StdMutex::new(self.client_product()),
                refreshes: Arc::clone(&self.refreshes),
            })
        }

        fn set_client_product(&self, product: rayucode_core::product::Product) {
            *self.product.lock().unwrap_or_else(|e| e.into_inner()) = product;
        }

        fn client_product(&self) -> rayucode_core::product::Product {
            *self.product.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn on_auth_changed(&self) {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
        }
    }

    let desktop_refreshes = Arc::new(AtomicUsize::new(0));
    let vscode_refreshes = Arc::new(AtomicUsize::new(0));
    let desktop_provider: Arc<dyn Provider> = Arc::new(ProductScopedRefreshProvider {
        product: StdMutex::new(rayucode_core::product::Product::Desktop),
        refreshes: Arc::clone(&desktop_refreshes),
    });
    let vscode_provider: Arc<dyn Provider> = Arc::new(ProductScopedRefreshProvider {
        product: StdMutex::new(rayucode_core::product::Product::Vscode),
        refreshes: Arc::clone(&vscode_refreshes),
    });

    let desktop_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&desktop_provider),
        Registry::empty(),
    )));
    let vscode_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&vscode_provider),
        Registry::empty(),
    )));
    let desktop_sid = desktop_agent.lock().await.session_id().to_string();
    let vscode_sid = vscode_agent.lock().await.session_id().to_string();
    let sessions: SessionAgents = Arc::new(
        crate::server::session_manager::SessionManager::from_agents(HashMap::from([
            (desktop_sid.clone(), Arc::clone(&desktop_agent)),
            (vscode_sid, Arc::clone(&vscode_agent)),
        ])),
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    handle_notify_auth_changed(
        501,
        Some("rayu".to_string()),
        None,
        false,
        rayucode_core::product::Product::Desktop,
        &desktop_provider,
        &desktop_provider,
        &sessions,
        desktop_sid.as_str(),
        &desktop_agent,
        &tx,
    )
    .await;

    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while desktop_refreshes.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        // Drain Done event so spawned task finishes cleanly.
        let _ = rx.recv().await;
    })
    .await
    .expect("desktop refresh should complete");
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;

    assert!(
        desktop_refreshes.load(Ordering::SeqCst) >= 1,
        "Desktop Rayu auth change must refresh Desktop session provider"
    );
    assert_eq!(
        vscode_refreshes.load(Ordering::SeqCst),
        0,
        "SEC-6: Desktop Rayu auth change must NOT touch VS Code session provider"
    );
}

#[tokio::test]
async fn duplicate_rayu_notify_auth_changed_coalesces_and_deduplicates_deferred_busy_refreshes() {
    use std::sync::atomic::AtomicUsize;

    struct CountingProductProvider {
        product: StdMutex<rayucode_core::product::Product>,
        refreshes: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl Provider for CountingProductProvider {
        async fn complete(
            &self,
            _messages: &[crate::message::Message],
            _tools: &[crate::message::ToolDefinition],
            _system: &str,
            _resume_session_id: Option<&str>,
        ) -> anyhow::Result<crate::provider::EventStream> {
            anyhow::bail!("unused")
        }
        fn name(&self) -> &str {
            "rayu"
        }
        fn model(&self) -> String {
            "deepseek-test".to_string()
        }
        fn set_model(&self, _model: &str) -> anyhow::Result<()> {
            Ok(())
        }
        fn available_models(&self) -> Vec<&'static str> {
            vec!["deepseek-test"]
        }
        fn set_client_product(&self, product: rayucode_core::product::Product) {
            *self.product.lock().unwrap() = product;
        }
        fn client_product(&self) -> rayucode_core::product::Product {
            *self.product.lock().unwrap()
        }
        fn on_auth_changed(&self) {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
        }
        fn on_auth_changed_preserve_current_provider(&self) {
            self.refreshes.fetch_add(1, Ordering::SeqCst);
        }
        fn fork(&self) -> Arc<dyn Provider> {
            Arc::new(Self {
                product: StdMutex::new(self.client_product()),
                refreshes: Arc::clone(&self.refreshes),
            })
        }
    }

    let _guard = EnvGuard::save(&["RAYU_AUTH_CONFIG_DIR", "RAYU_HOME", "RAYU_API_KEY"]);
    let temp = tempfile::tempdir().unwrap();
    crate::env::set_var("RAYU_AUTH_CONFIG_DIR", temp.path());
    crate::env::set_var("RAYU_HOME", temp.path());

    // 1) Deduplicating `spawn_deferred_auth_refreshes`: 10 rapid calls targeting
    //    the same busy agent must only trigger 1 deferred refresh once it unlocks.
    let busy_refreshes = Arc::new(AtomicUsize::new(0));
    let busy_provider: Arc<dyn Provider> = Arc::new(CountingProductProvider {
        product: StdMutex::new(rayucode_core::product::Product::Vscode),
        refreshes: Arc::clone(&busy_refreshes),
    });
    let busy_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&busy_provider),
        Registry::empty(),
    )));
    let lock = busy_agent.lock().await;
    for _ in 0..10 {
        spawn_deferred_auth_refreshes(
            vec![Arc::downgrade(&busy_agent)],
            Some(rayucode_core::product::Product::Vscode),
        );
    }
    drop(lock);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while busy_refreshes.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("deferred refresh must execute once agent is idle");
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert_eq!(
        busy_refreshes.load(Ordering::SeqCst),
        1,
        "10 stacked deferred auth refreshes on one busy agent must coalesce into 1"
    );

    // 2) Rapid duplicate `handle_notify_auth_changed("rayu")` with unchanged
    //    credentials on the same session coalesces and avoids storming refreshes.
    let req_refreshes = Arc::new(AtomicUsize::new(0));
    let req_provider: Arc<dyn Provider> = Arc::new(CountingProductProvider {
        product: StdMutex::new(rayucode_core::product::Product::Vscode),
        refreshes: Arc::clone(&req_refreshes),
    });
    let req_agent = Arc::new(Mutex::new(Agent::new(
        Arc::clone(&req_provider),
        Registry::empty(),
    )));
    let req_sid = req_agent.lock().await.session_id().to_string();
    let sessions: SessionAgents =
        Arc::new(crate::server::session_manager::SessionManager::from_agents(
            HashMap::from([(req_sid.clone(), Arc::clone(&req_agent))]),
        ));
    let (tx, mut rx) = mpsc::unbounded_channel();
    for id in 900..905 {
        handle_notify_auth_changed(
            id,
            Some("rayu".to_string()),
            None,
            false,
            rayucode_core::product::Product::Vscode,
            &req_provider,
            &req_provider,
            &sessions,
            req_sid.as_str(),
            &req_agent,
            &tx,
        )
        .await;
    }
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let mut done_count = 0usize;
        while done_count < 5 {
            if let Some(ServerEvent::Done { id }) = rx.recv().await
                && (900..905).contains(&id)
            {
                done_count += 1;
            }
        }
    })
    .await
    .expect("all 5 notify_auth_changed calls must acknowledge Done");
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    assert_eq!(
        req_refreshes.load(Ordering::SeqCst),
        1,
        "5 rapid identical Rayu auth notifications must coalesce into 1 refresh"
    );
}
