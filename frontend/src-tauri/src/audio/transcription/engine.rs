use super::dashscope_provider::{
    workspace_endpoint, DashscopeProvider, DASHSCOPE_MODEL, DASHSCOPE_PROVIDER,
};
use super::groq_provider::{GroqProvider, GROQ_PROVIDER};
use super::parakeet_provider::ParakeetProvider;
use super::provider::{TranscriptionError, TranscriptionProvider};
use super::whisper_provider::WhisperProvider;
use crate::api::api::TranscriptConfig;
use crate::database::models::TranscriptSetting;
use crate::database::repositories::setting::SettingsRepository;
use crate::state::AppState;
use crate::{parakeet_engine, whisper_engine};
use sqlx::SqlitePool;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tauri::{AppHandle, Manager, Runtime};

const WHISPER_PROVIDER: &str = "localWhisper";
const PARAKEET_PROVIDER: &str = "parakeet";

pub(crate) enum PreparedAdapter {
    Segmented(Arc<dyn TranscriptionProvider>),
    Streaming(DashscopeProvider),
}

impl PreparedAdapter {
    pub(crate) fn provider_name(&self) -> &'static str {
        match self {
            Self::Segmented(adapter) => adapter.provider_name(),
            Self::Streaming(_) => DASHSCOPE_PROVIDER,
        }
    }

    pub(crate) async fn get_current_model(&self) -> Option<String> {
        match self {
            Self::Segmented(adapter) => adapter.get_current_model().await,
            Self::Streaming(_) => Some(DASHSCOPE_MODEL.into()),
        }
    }

    pub(crate) async fn unload_model(&self) {
        if let Self::Segmented(adapter) = self {
            adapter.unload_model().await;
        }
    }
}

type Preparation =
    Pin<Box<dyn Future<Output = Result<PreparedAdapter, TranscriptionError>> + Send>>;

struct CredentialColumn {
    name: &'static str,
    read: fn(&TranscriptSetting) -> Option<&str>,
}

pub(crate) struct ProviderRegistration {
    id: &'static str,
    credential: Option<CredentialColumn>,
    pub(crate) workspace_required: bool,
    prepare: fn(Option<String>, Option<String>, Option<String>) -> Preparation,
}

impl ProviderRegistration {
    pub(crate) fn credential_column(&self) -> Option<&'static str> {
        self.credential.as_ref().map(|column| column.name)
    }

    pub(crate) fn read_key<'row>(&self, setting: &'row TranscriptSetting) -> Option<&'row str> {
        (self.credential.as_ref()?.read)(setting)
    }

    pub(crate) fn validate(
        &self,
        model: &str,
        api_key: Option<&str>,
    ) -> Result<(), TranscriptionError> {
        if model.trim().is_empty() {
            return Err(TranscriptionError::Configuration(
                "Choose a transcription model in Transcription settings".into(),
            ));
        }
        if self.credential.is_some() && api_key.map_or(true, |key| key.trim().is_empty()) {
            return Err(TranscriptionError::Configuration(format!(
                "Enter the API key for {} in Transcription settings",
                self.id
            )));
        }
        Ok(())
    }
}

static REGISTERED_PROVIDERS: &[ProviderRegistration] = &[
    ProviderRegistration {
        id: WHISPER_PROVIDER,
        credential: None,
        workspace_required: false,
        prepare: prepare_whisper,
    },
    ProviderRegistration {
        id: PARAKEET_PROVIDER,
        credential: None,
        workspace_required: false,
        prepare: prepare_parakeet,
    },
    ProviderRegistration {
        id: GROQ_PROVIDER,
        credential: Some(CredentialColumn {
            name: "groqApiKey",
            read: |setting| setting.groq_api_key.as_deref(),
        }),
        workspace_required: false,
        prepare: prepare_groq,
    },
    ProviderRegistration {
        id: DASHSCOPE_PROVIDER,
        credential: Some(CredentialColumn {
            name: "dashscopeApiKey",
            read: |setting| setting.dashscope_api_key.as_deref(),
        }),
        workspace_required: true,
        prepare: prepare_dashscope,
    },
    #[cfg(test)]
    tests::FIXTURE_PROVIDER,
];

pub(crate) fn registered_provider(id: &str) -> Option<&'static ProviderRegistration> {
    REGISTERED_PROVIDERS
        .iter()
        .find(|provider| provider.id == id)
}

pub(crate) fn default_transcript_config() -> TranscriptConfig {
    TranscriptConfig {
        provider: PARAKEET_PROVIDER.to_string(),
        model: crate::config::DEFAULT_PARAKEET_MODEL.to_string(),
        api_key: None,
        workspace_id: None,
        has_api_key: None,
    }
}

pub(crate) async fn load_transcript_config(
    pool: &SqlitePool,
) -> Result<Option<TranscriptConfig>, sqlx::Error> {
    let setting = SettingsRepository::get_transcript_config(pool).await?;
    Ok(setting.map(|setting| {
        let registration = registered_provider(&setting.provider);
        let api_key = registration
            .and_then(|provider| provider.read_key(&setting))
            .map(str::to_owned);
        TranscriptConfig {
            provider: setting.provider,
            model: setting.model,
            api_key,
            workspace_id: registration
                .filter(|provider| provider.workspace_required)
                .and(setting.dashscope_workspace_id),
            has_api_key: None,
        }
    }))
}

pub(crate) fn public_transcript_config(mut config: TranscriptConfig) -> TranscriptConfig {
    if registered_provider(&config.provider).is_some_and(|provider| provider.workspace_required) {
        config.has_api_key = Some(
            config
                .api_key
                .take()
                .is_some_and(|key| !key.trim().is_empty()),
        );
    }
    config
}

pub(crate) async fn store_transcript_config(
    pool: &SqlitePool,
    provider: &str,
    model: &str,
    api_key: Option<&str>,
    workspace_id: Option<&str>,
) -> Result<(), String> {
    let provider = provider.trim();
    let model = model.trim();
    let registration = require_registered_provider(provider).map_err(|error| error.to_string())?;
    let api_key = api_key.map(str::trim).filter(|key| !key.is_empty());
    if registration.workspace_required {
        let workspace_id = workspace_id.unwrap_or_default().trim();
        validate_dashscope(model, workspace_id).map_err(|error| error.to_string())?;
        if let Some(api_key) = api_key {
            DashscopeProvider::new(workspace_id, api_key).map_err(|error| error.to_string())?;
        }
        return match SettingsRepository::save_dashscope_config(pool, model, workspace_id, api_key)
            .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err("请为此百炼 Workspace 填写 API Key".into()),
            Err(_) => Err("无法保存百炼转录设置".into()),
        };
    }
    let credential_column = registration.credential_column();
    let stored_setting = if credential_column.is_some() && api_key.is_none() {
        SettingsRepository::get_transcript_config(pool)
            .await
            .map_err(|_| "Could not read Transcription settings".to_string())?
    } else {
        None
    };
    let effective_key = api_key.or_else(|| {
        stored_setting
            .as_ref()
            .and_then(|setting| registration.read_key(setting))
    });
    registration
        .validate(model, effective_key)
        .map_err(|error| error.to_string())?;
    SettingsRepository::save_transcript_config_with_key(
        pool,
        provider,
        model,
        credential_column.zip(api_key),
    )
    .await
    .map_err(|_| "Could not save Transcription settings".to_string())
}

pub(crate) async fn prepare_transcription<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<PreparedAdapter, String> {
    let state = app
        .try_state::<AppState>()
        .ok_or_else(|| "Transcription settings are not ready".to_string())?;
    let config = load_transcript_config(state.db_manager.pool())
        .await
        .map_err(|_| "Could not read Transcription settings".to_string())?;
    prepare_adapter(config)
        .await
        .map_err(|error| error.to_string())
}

async fn prepare_adapter(
    config: Option<TranscriptConfig>,
) -> Result<PreparedAdapter, TranscriptionError> {
    let (provider, model, api_key, workspace_id) = match config {
        Some(config) => (
            config.provider,
            Some(config.model),
            config.api_key,
            config.workspace_id,
        ),
        None => (PARAKEET_PROVIDER.to_string(), None, None, None),
    };
    let registration = require_registered_provider(&provider)?;
    if let Some(model) = &model {
        if !registration.workspace_required {
            registration.validate(model, api_key.as_deref())?;
        }
    }
    (registration.prepare)(model, api_key, workspace_id).await
}

fn require_registered_provider(
    id: &str,
) -> Result<&'static ProviderRegistration, TranscriptionError> {
    registered_provider(id).ok_or_else(|| {
        TranscriptionError::Configuration(format!("Unsupported transcription provider '{id}'"))
    })
}

fn prepare_whisper(
    model: Option<String>,
    _api_key: Option<String>,
    _workspace_id: Option<String>,
) -> Preparation {
    Box::pin(async move {
        use whisper_engine::commands::{whisper_init, WHISPER_ENGINE};

        let model = model.ok_or_else(|| {
            TranscriptionError::Configuration("Choose a local Whisper model".into())
        })?;
        whisper_init()
            .await
            .map_err(TranscriptionError::EngineFailed)?;
        let engine = WHISPER_ENGINE
            .lock()
            .unwrap()
            .clone()
            .ok_or(TranscriptionError::ModelNotLoaded)?;
        if engine.get_current_model().await.as_deref() != Some(model.as_str()) {
            engine
                .discover_models()
                .await
                .map_err(|error| TranscriptionError::EngineFailed(error.to_string()))?;
            engine
                .load_model(&model)
                .await
                .map_err(|error| TranscriptionError::EngineFailed(error.to_string()))?;
        }
        Ok(PreparedAdapter::Segmented(Arc::new(WhisperProvider::new(
            engine, model,
        ))))
    })
}

fn prepare_parakeet(
    model: Option<String>,
    _api_key: Option<String>,
    _workspace_id: Option<String>,
) -> Preparation {
    Box::pin(async move {
        use parakeet_engine::commands::{
            load_available_parakeet_model, parakeet_init, PARAKEET_ENGINE,
        };

        parakeet_init()
            .await
            .map_err(TranscriptionError::EngineFailed)?;
        let engine = PARAKEET_ENGINE
            .lock()
            .unwrap()
            .clone()
            .ok_or(TranscriptionError::ModelNotLoaded)?;
        let model = if let Some(model) = model {
            if engine.get_current_model().await.as_deref() != Some(model.as_str()) {
                engine
                    .discover_models()
                    .await
                    .map_err(|error| TranscriptionError::EngineFailed(error.to_string()))?;
                engine
                    .load_model(&model)
                    .await
                    .map_err(|error| TranscriptionError::EngineFailed(error.to_string()))?;
            }
            model
        } else {
            load_available_parakeet_model()
                .await
                .map_err(TranscriptionError::EngineFailed)?
        };
        Ok(PreparedAdapter::Segmented(Arc::new(ParakeetProvider::new(
            engine, model,
        ))))
    })
}

fn prepare_groq(
    model: Option<String>,
    api_key: Option<String>,
    _workspace_id: Option<String>,
) -> Preparation {
    Box::pin(async move {
        Ok(PreparedAdapter::Segmented(Arc::new(GroqProvider::new(
            model.unwrap_or_default(),
            api_key.as_deref().unwrap_or_default(),
        )?)))
    })
}

fn validate_dashscope(model: &str, workspace_id: &str) -> Result<(), TranscriptionError> {
    if model != DASHSCOPE_MODEL {
        return Err(TranscriptionError::Configuration(
            "请选择百炼流式转录模型".into(),
        ));
    }
    workspace_endpoint(workspace_id)?;
    Ok(())
}

fn prepare_dashscope(
    model: Option<String>,
    api_key: Option<String>,
    workspace_id: Option<String>,
) -> Preparation {
    Box::pin(async move {
        let workspace_id = workspace_id.as_deref().unwrap_or_default();
        validate_dashscope(model.as_deref().unwrap_or_default(), workspace_id)?;
        Ok(PreparedAdapter::Streaming(DashscopeProvider::new(
            workspace_id,
            api_key.as_deref().unwrap_or_default(),
        )?))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::transcription::provider::TranscriptResult;
    use async_trait::async_trait;

    struct FixtureAdapter(String);

    #[async_trait]
    impl TranscriptionProvider for FixtureAdapter {
        async fn transcribe(
            &self,
            _audio: Vec<f32>,
            _language: Option<String>,
        ) -> Result<TranscriptResult, TranscriptionError> {
            Ok(TranscriptResult::from_chunk(
                self.provider_name(),
                self.0.clone(),
                "好".into(),
                1.0,
            ))
        }

        async fn is_model_loaded(&self) -> bool {
            true
        }

        async fn get_current_model(&self) -> Option<String> {
            Some(self.0.clone())
        }

        fn provider_name(&self) -> &'static str {
            "fixture-asr"
        }
    }

    pub(super) const FIXTURE_PROVIDER: ProviderRegistration = ProviderRegistration {
        id: "fixture-asr",
        credential: None,
        workspace_required: false,
        prepare: |model, _api_key, _workspace_id| {
            Box::pin(async move {
                Ok(PreparedAdapter::Segmented(Arc::new(FixtureAdapter(
                    model.unwrap(),
                ))))
            })
        },
    };

    async fn legacy_settings_pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::raw_sql(include_str!(
            "../../../migrations/20250916100000_initial_schema.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    async fn add_bailian_columns(pool: &SqlitePool) {
        sqlx::raw_sql(include_str!(
            "../../../migrations/20261202000000_add_dashscope_transcription.sql"
        ))
        .execute(pool)
        .await
        .unwrap();
    }

    async fn settings_pool() -> SqlitePool {
        let pool = legacy_settings_pool().await;
        add_bailian_columns(&pool).await;
        pool
    }

    #[tokio::test]
    async fn prepares_registered_adapter_via_the_same_entry_point() {
        let pool = settings_pool().await;
        assert!(load_transcript_config(&pool).await.unwrap().is_none());
        store_transcript_config(&pool, "fixture-asr", "test-model", None, None)
            .await
            .unwrap();
        let PreparedAdapter::Segmented(adapter) =
            prepare_adapter(load_transcript_config(&pool).await.unwrap())
                .await
                .unwrap()
        else {
            panic!("expected a segmented adapter");
        };
        let result = adapter.transcribe(vec![0.0; 16_000], None).await.unwrap();
        assert_eq!(result.provider, "fixture-asr");
        assert_eq!(result.model, "test-model");
        assert_eq!(result.text, "好");
    }

    #[tokio::test]
    async fn each_prepared_groq_adapter_keeps_its_model() {
        let pool = settings_pool().await;
        store_transcript_config(
            &pool,
            GROQ_PROVIDER,
            "whisper-large-v3",
            Some("fixture-key"),
            None,
        )
        .await
        .unwrap();
        let first = prepare_adapter(load_transcript_config(&pool).await.unwrap())
            .await
            .unwrap();
        store_transcript_config(&pool, GROQ_PROVIDER, "changed-model", None, None)
            .await
            .unwrap();
        let next_config = load_transcript_config(&pool).await.unwrap().unwrap();
        assert_eq!(next_config.api_key.as_deref(), Some("fixture-key"));
        let next = prepare_adapter(Some(next_config)).await.unwrap();
        assert_eq!(
            first.get_current_model().await.as_deref(),
            Some("whisper-large-v3")
        );
        assert_eq!(
            next.get_current_model().await.as_deref(),
            Some("changed-model")
        );
    }

    #[tokio::test]
    async fn unregistered_or_missing_credentials_configurations_fail() {
        for provider in ["unregistered-asr", GROQ_PROVIDER] {
            let result = prepare_adapter(Some(TranscriptConfig {
                provider: provider.into(),
                model: "fixture-model".into(),
                api_key: None,
                workspace_id: None,
                has_api_key: None,
            }))
            .await;
            assert!(matches!(result, Err(TranscriptionError::Configuration(_))));
        }
        assert_eq!(default_transcript_config().provider, PARAKEET_PROVIDER);
    }

    #[tokio::test]
    async fn rejected_credential_update_keeps_the_previous_model_and_key() {
        let pool = settings_pool().await;
        store_transcript_config(
            &pool,
            GROQ_PROVIDER,
            "previous-model",
            Some("fixture-key"),
            None,
        )
        .await
        .unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_fixture_key BEFORE UPDATE OF groqApiKey ON transcript_settings \
             WHEN NEW.groqApiKey = 'reject-key' BEGIN SELECT RAISE(ABORT, 'invalid key'); END",
        )
        .execute(&pool)
        .await
        .unwrap();

        assert!(store_transcript_config(
            &pool,
            GROQ_PROVIDER,
            "changed-model",
            Some("reject-key"),
            None
        )
        .await
        .is_err());
        let config = load_transcript_config(&pool).await.unwrap().unwrap();
        assert_eq!(config.model, "previous-model");
        assert_eq!(config.api_key.as_deref(), Some("fixture-key"));
    }

    #[tokio::test]
    async fn bailian_credentials_are_isolated_and_workspace_changes_are_atomic() {
        let pool = legacy_settings_pool().await;
        sqlx::query("INSERT INTO transcript_settings (id, provider, model, groqApiKey) VALUES ('1', 'groq', 'whisper-large-v3', 'groq-fixture')")
            .execute(&pool).await.unwrap();
        add_bailian_columns(&pool).await;
        let migrated = load_transcript_config(&pool).await.unwrap().unwrap();
        assert_eq!(migrated.provider, GROQ_PROVIDER);
        assert_eq!(migrated.model, "whisper-large-v3");
        assert_eq!(migrated.api_key.as_deref(), Some("groq-fixture"));
        store_transcript_config(
            &pool,
            DASHSCOPE_PROVIDER,
            DASHSCOPE_MODEL,
            Some("fixture-key"),
            Some("llm-first"),
        )
        .await
        .unwrap();
        store_transcript_config(
            &pool,
            DASHSCOPE_PROVIDER,
            DASHSCOPE_MODEL,
            None,
            Some("llm-first"),
        )
        .await
        .unwrap();
        assert!(store_transcript_config(
            &pool,
            DASHSCOPE_PROVIDER,
            DASHSCOPE_MODEL,
            None,
            Some("llm-second")
        )
        .await
        .is_err());
        let config = load_transcript_config(&pool).await.unwrap().unwrap();
        assert_eq!(config.workspace_id.as_deref(), Some("llm-first"));
        assert_eq!(config.api_key.as_deref(), Some("fixture-key"));
        let public = serde_json::to_value(public_transcript_config(config)).unwrap();
        assert_eq!(public["hasApiKey"], true);
        assert_eq!(public["workspaceId"], "llm-first");
        assert!(public["apiKey"].is_null());
        store_transcript_config(&pool, GROQ_PROVIDER, "whisper-large-v3", None, None)
            .await
            .unwrap();
        assert_eq!(
            load_transcript_config(&pool)
                .await
                .unwrap()
                .unwrap()
                .api_key
                .as_deref(),
            Some("groq-fixture")
        );
        store_transcript_config(
            &pool,
            DASHSCOPE_PROVIDER,
            DASHSCOPE_MODEL,
            Some("new-fixture"),
            Some("llm-second"),
        )
        .await
        .unwrap();
        let saved = load_transcript_config(&pool).await.unwrap().unwrap();
        assert_eq!(saved.workspace_id.as_deref(), Some("llm-second"));
        assert_eq!(saved.api_key.as_deref(), Some("new-fixture"));
        assert!(matches!(
            prepare_adapter(Some(saved)).await.unwrap(),
            PreparedAdapter::Streaming(_)
        ));
    }
}
