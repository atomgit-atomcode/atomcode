//! Compiled, read-only provider presets.
//!
//! A preset carries stable per-vendor connection + auth defaults so the
//! `/provider` flow can offer "pick a vendor, add a key" instead of asking for
//! low-level fields. Presets are NOT persistence owners: a provider *account*
//! (see [`super::provider`]) references a preset by `id`, and every preset field
//! remains overridable by that account. Model recommendation / discovery data is
//! deliberately kept out of this module (it lives in the future model catalog);
//! presets hold only stable connection metadata.
//!
//! The registry is curated, not exhaustive. An unknown vendor id resolves to the
//! generic OpenAI-compatible preset via [`preset_or_compatible`], so a custom
//! endpoint is always reachable without waiting for a release.

/// Wire protocol a preset speaks. Maps 1:1 to the `type = "..."` string that
/// `provider_factory` dispatches on (`ProviderConfig.provider_type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderType {
    OpenAi,
    Anthropic,
    DeepSeekMessages,
    Ollama,
    /// OpenAI **Responses API** (`/responses`). A distinct wire from
    /// [`ProviderType::OpenAi`] (chat/completions): different endpoint, tool
    /// shape, and SSE event family.
    Responses,
}

impl ProviderType {
    /// The wire `type` string used by the provider factory and persisted config.
    pub fn wire(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::DeepSeekMessages => "deepseek-messages",
            Self::Ollama => "ollama",
            Self::Responses => "responses",
        }
    }
}

/// How an account authenticates against a preset. `OAuth` is reserved for future
/// adapters (e.g. GitHub Copilot, deferred); no current preset uses it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthKind {
    ApiKey,
    OAuth,
    None,
}

/// Where a preset's selectable model list comes from. This is only a hint for the
/// wizard/discovery layer; the actual model data is populated elsewhere.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModelSource {
    Embedded,
    DiscoveryApi,
    Manual,
}

/// A compiled vendor preset. All fields are `'static` — presets live in the
/// binary and are never mutated or persisted.
#[derive(Debug, Clone, Copy)]
pub struct ProviderPreset {
    pub id: &'static str,
    pub display_name: &'static str,
    pub provider_type: ProviderType,
    pub default_base_url: Option<&'static str>,
    pub auth_kind: AuthKind,
    pub api_key_env: Option<&'static str>,
    pub model_source: ModelSource,
}

/// Generic OpenAI-compatible custom endpoint, and the fallback for unknown ids.
pub const OPENAI_COMPATIBLE: ProviderPreset = ProviderPreset {
    id: "openai-compatible",
    display_name: "OpenAI-compatible endpoint",
    provider_type: ProviderType::OpenAi,
    default_base_url: None,
    auth_kind: AuthKind::ApiKey,
    api_key_env: None,
    model_source: ModelSource::Manual,
};

/// Generic Anthropic-compatible custom endpoint.
pub const ANTHROPIC_COMPATIBLE: ProviderPreset = ProviderPreset {
    id: "anthropic-compatible",
    display_name: "Anthropic-compatible endpoint",
    provider_type: ProviderType::Anthropic,
    default_base_url: None,
    auth_kind: AuthKind::ApiKey,
    api_key_env: None,
    model_source: ModelSource::Manual,
};

/// Generic OpenAI **Responses API** custom endpoint. Same auth family as
/// [`OPENAI_COMPATIBLE`] but a distinct wire (`/responses`); the base URL is
/// the OpenAI default and is meant to be overridden per account for
/// Responses-speaking gateways.
pub const RESPONSES_COMPATIBLE: ProviderPreset = ProviderPreset {
    id: "openai-responses",
    display_name: "OpenAI Responses endpoint",
    provider_type: ProviderType::Responses,
    default_base_url: Some("https://api.openai.com/v1"),
    auth_kind: AuthKind::ApiKey,
    api_key_env: Some("OPENAI_API_KEY"),
    model_source: ModelSource::Manual,
};

/// The curated preset registry, in display order. Curated, not exhaustive —
/// every field is overridable by the referencing account, and an unlisted
/// vendor falls back to [`OPENAI_COMPATIBLE`]. Default base URLs are best-effort
/// vendor defaults and may be overridden per account.
pub const PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        id: "deepseek",
        display_name: "DeepSeek",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.deepseek.com/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("DEEPSEEK_API_KEY"),
        model_source: ModelSource::DiscoveryApi,
    },
    ProviderPreset {
        id: "zhipu",
        display_name: "Zhipu AI",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://open.bigmodel.cn/api/paas/v4"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("ZHIPUAI_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        // Zhipu's coding-plan endpoint: same account / `ZHIPUAI_API_KEY`, but the
        // `/api/coding/paas/v4` base URL (billed under the GLM coding plan) rather
        // than the token-based `/api/paas/v4`. A separate preset so it is one-click
        // selectable instead of a manual base-url override.
        id: "zhipu-coding",
        display_name: "Zhipu AI Coding Plan",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://open.bigmodel.cn/api/coding/paas/v4"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("ZHIPUAI_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "openrouter",
        display_name: "OpenRouter",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://openrouter.ai/api/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("OPENROUTER_API_KEY"),
        model_source: ModelSource::DiscoveryApi,
    },
    ProviderPreset {
        id: "taotoken",
        display_name: "TaoToken",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://taotoken.net/api/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: None,
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "minimax",
        display_name: "MiniMax",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.minimaxi.com/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("MINIMAX_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        // The subscription uses its own key. Do not inherit a pay-as-you-go
        // MINIMAX_API_KEY when a person selects the Token Plan offer.
        // https://platform.minimax.cn/docs/m-plan/intro
        // https://platform.minimax.cn/docs/api-reference/text-openai-api
        id: "minimax-token-plan",
        display_name: "MiniMax Token Plan",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.minimax.cn/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("MINIMAX_TOKEN_PLAN_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "moonshot",
        display_name: "Moonshot AI",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.moonshot.cn/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("MOONSHOT_API_KEY"),
        model_source: ModelSource::DiscoveryApi,
    },
    ProviderPreset {
        id: "kimi-code",
        display_name: "Kimi Code",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.kimi.com/coding/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("KIMI_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "aliyun",
        display_name: "Alibaba Cloud Model Studio",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://dashscope.aliyuncs.com/compatible-mode/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("DASHSCOPE_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "aliyun-token-plan",
        display_name: "Alibaba Cloud Token Plan",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some(
            "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1",
        ),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("ALIBABA_TOKEN_PLAN_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "aliyun-coding",
        display_name: "Alibaba Cloud Coding Plan",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://coding.dashscope.aliyuncs.com/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("ALIBABA_CODING_PLAN_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "xiaomi-mimo",
        display_name: "Xiaomi MiMo",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.xiaomimimo.com/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("MIMO_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "xiaomi-token-plan",
        display_name: "Xiaomi MiMo Token Plan",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://token-plan-cn.xiaomimimo.com/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("MIMO_TOKEN_PLAN_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "longcat",
        display_name: "LongCat",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.longcat.chat/openai/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("LONGCAT_API_KEY"),
        model_source: ModelSource::DiscoveryApi,
    },
    ProviderPreset {
        id: "volcengine",
        display_name: "Volcengine Ark",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://ark.cn-beijing.volces.com/api/v3"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("ARK_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        // Coding Plan must use its dedicated path; /api/v3 is billed separately.
        // https://docs.volcengine.com/docs/ark/coding-plan-personal-get-started
        id: "volcengine-coding",
        display_name: "Volcengine Ark Coding Plan",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://ark.cn-beijing.volces.com/api/coding/v3"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("ARK_CODING_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "tencent-tokenhub",
        display_name: "Tencent TokenHub",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://tokenhub.tencentmaas.com/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("TENCENT_TOKENHUB_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "tencent-token-plan",
        display_name: "Tencent Token Plan",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://tokenhub.tencentmaas.com/plan/v3"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("TENCENT_TOKEN_PLAN_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "tencent-coding",
        display_name: "Tencent Coding Plan",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.lkeap.cloud.tencent.com/coding/v3"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("TENCENT_CODING_PLAN_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "siliconflow",
        display_name: "SiliconFlow",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.siliconflow.cn/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("SILICONFLOW_API_KEY"),
        model_source: ModelSource::DiscoveryApi,
    },
    ProviderPreset {
        id: "deepseek-messages",
        display_name: "DeepSeek (Messages API)",
        provider_type: ProviderType::DeepSeekMessages,
        default_base_url: Some("https://api.deepseek.com/anthropic"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("DEEPSEEK_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "atomgit",
        display_name: "AtomGit",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://llm-api.atomgit.com/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: None,
        model_source: ModelSource::DiscoveryApi,
    },
    ProviderPreset {
        id: "opencode",
        display_name: "OpenCode Zen (OpenAI-compatible)",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://opencode.ai/zen/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("OPENCODE_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "openai",
        display_name: "OpenAI",
        provider_type: ProviderType::OpenAi,
        default_base_url: Some("https://api.openai.com/v1"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("OPENAI_API_KEY"),
        model_source: ModelSource::DiscoveryApi,
    },
    ProviderPreset {
        id: "anthropic",
        display_name: "Anthropic",
        provider_type: ProviderType::Anthropic,
        default_base_url: Some("https://api.anthropic.com"),
        auth_kind: AuthKind::ApiKey,
        api_key_env: Some("ANTHROPIC_API_KEY"),
        model_source: ModelSource::Manual,
    },
    ProviderPreset {
        id: "ollama",
        display_name: "Ollama",
        provider_type: ProviderType::Ollama,
        default_base_url: Some("http://localhost:11434"),
        auth_kind: AuthKind::None,
        api_key_env: None,
        model_source: ModelSource::DiscoveryApi,
    },
    OPENAI_COMPATIBLE,
    ANTHROPIC_COMPATIBLE,
    RESPONSES_COMPATIBLE,
];

/// Exact lookup of a preset by its `id`.
pub fn preset(id: &str) -> Option<&'static ProviderPreset> {
    PRESETS.iter().find(|p| p.id == id)
}

/// Resolve a preset by id, falling back to the generic OpenAI-compatible preset
/// for unknown ids (custom endpoints / unrecognised vendors always resolve).
pub fn preset_or_compatible(id: &str) -> &'static ProviderPreset {
    preset(id).unwrap_or(&OPENAI_COMPATIBLE)
}

/// The preset id an account's `provider` means.
///
/// A `[providers.*]` entry names its protocol in `type`, and two of those names
/// are not preset ids. Kept as they are, they would count as an unknown vendor,
/// and a Claude or Responses account would be sent OpenAI chat requests.
pub fn account_preset_id(name: &str) -> &str {
    match name {
        "claude" => "anthropic",
        "responses" => RESPONSES_COMPATIBLE.id,
        other => other,
    }
}

/// Connection choices for a vendor. Matching indices in `base_urls` refer to
/// the same service/plan; changing protocol must never switch billing routes.
/// `preset_id` is an existing persisted protocol, not a new account format.
#[derive(Debug, Clone, Copy)]
pub struct ProviderConnection {
    pub preset_id: &'static str,
    pub provider_type: ProviderType,
    pub base_urls: &'static [&'static str],
}

/// Only protocols and address pairs documented by the service are offered.
/// Single-protocol vendors use their ordinary preset without extra controls.
pub fn connections(id: &str) -> &'static [ProviderConnection] {
    match id {
        "taotoken" => &[
            ProviderConnection {
                preset_id: "taotoken",
                provider_type: ProviderType::OpenAi,
                base_urls: &[
                    "https://taotoken.net/api/v1",
                    "https://api.taotoken.net/v1",
                    "https://api.taotoken.net/coding/v1",
                    "https://api.taotoken.net/token/v1",
                ],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &[
                    "https://taotoken.net/api",
                    "https://api.taotoken.net",
                    "https://api.taotoken.net/coding",
                    "https://api.taotoken.net/token",
                ],
            },
        ],
        "aliyun" => &[
            ProviderConnection {
                preset_id: "aliyun",
                provider_type: ProviderType::OpenAi,
                base_urls: &[
                    "https://dashscope.aliyuncs.com/compatible-mode/v1",
                    "https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1",
                    "https://dashscope-intl.aliyuncs.com/compatible-mode/v1",
                    "https://dashscope-us.aliyuncs.com/compatible-mode/v1",
                    "https://cn-hongkong.dashscope.aliyuncs.com/compatible-mode/v1",
                ],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &[
                    "https://dashscope.aliyuncs.com/apps/anthropic",
                    "https://token-plan.cn-beijing.maas.aliyuncs.com/apps/anthropic",
                    "https://dashscope-intl.aliyuncs.com/apps/anthropic",
                    "https://dashscope-us.aliyuncs.com/apps/anthropic",
                    "https://cn-hongkong.dashscope.aliyuncs.com/apps/anthropic",
                ],
            },
        ],
        // https://docs.bigmodel.cn/cn/guide/develop/claude/introduction
        "zhipu" => &[
            ProviderConnection {
                preset_id: "zhipu",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://open.bigmodel.cn/api/paas/v4"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://open.bigmodel.cn/api/anthropic"],
            },
        ],
        // https://docs.bigmodel.cn/cn/coding-plan/tool/claude
        "zhipu-coding" => &[
            ProviderConnection {
                preset_id: "zhipu-coding",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://open.bigmodel.cn/api/coding/paas/v4"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://open.bigmodel.cn/api/anthropic"],
            },
        ],
        // https://github.com/MiniMax-AI/Mini-Agent/blob/main/mini_agent/config/config-example.yaml
        "minimax" => &[
            ProviderConnection {
                preset_id: "minimax",
                provider_type: ProviderType::OpenAi,
                base_urls: &[
                    "https://api.minimaxi.com/v1",
                    "https://api.minimax.cn/v1",
                    "https://api.minimax.io/v1",
                ],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &[
                    "https://api.minimaxi.com/anthropic",
                    "https://api.minimax.cn/anthropic",
                    "https://api.minimax.io/anthropic",
                ],
            },
        ],
        // https://platform.minimax.cn/docs/m-plan/quickstart
        "minimax-token-plan" => &[
            ProviderConnection {
                preset_id: "minimax-token-plan",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://api.minimax.cn/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://api.minimax.cn/anthropic"],
            },
        ],
        // https://platform.kimi.com/docs/api/messages
        "moonshot" => &[
            ProviderConnection {
                preset_id: "moonshot",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://api.moonshot.cn/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://api.moonshot.cn/anthropic"],
            },
        ],
        // https://mimo.mi.com/docs/tokenplan/integration
        "xiaomi-mimo" => &[
            ProviderConnection {
                preset_id: "xiaomi-mimo",
                provider_type: ProviderType::OpenAi,
                base_urls: &[
                    "https://api.xiaomimimo.com/v1",
                    "https://token-plan-cn.xiaomimimo.com/v1",
                ],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &[
                    "https://api.xiaomimimo.com/anthropic",
                    "https://token-plan-cn.xiaomimimo.com/anthropic",
                ],
            },
        ],
        // https://longcat.chat/platform/docs/APIDocs.html
        "longcat" => &[
            ProviderConnection {
                preset_id: "longcat",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://api.longcat.chat/openai/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://api.longcat.chat/anthropic"],
            },
        ],
        // https://docs.volcengine.com/docs/ark/messages-api
        "volcengine" => &[
            ProviderConnection {
                preset_id: "volcengine",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://ark.cn-beijing.volces.com/api/v3"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://ark.cn-beijing.volces.com/api/compatible"],
            },
        ],
        // https://console.volcengine.com/ark/region%3Acn-beijing/docs/coding-plan-personal-ai-claude-code
        "volcengine-coding" => &[
            ProviderConnection {
                preset_id: "volcengine-coding",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://ark.cn-beijing.volces.com/api/coding/v3"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://ark.cn-beijing.volces.com/api/coding"],
            },
        ],
        // https://docs.siliconflow.cn/docs/api/messages-post
        "siliconflow" => &[
            ProviderConnection {
                preset_id: "siliconflow",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://api.siliconflow.cn/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://api.siliconflow.cn"],
            },
        ],
        // https://openrouter.ai/docs/guides/coding-agents/claude-code-integration
        "openrouter" => &[
            ProviderConnection {
                preset_id: "openrouter",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://openrouter.ai/api/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://openrouter.ai/api"],
            },
        ],
        "aliyun-token-plan" => &[
            ProviderConnection {
                preset_id: "aliyun-token-plan",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://token-plan.cn-beijing.maas.aliyuncs.com/apps/anthropic"],
            },
        ],
        "aliyun-coding" => &[
            ProviderConnection {
                preset_id: "aliyun-coding",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://coding.dashscope.aliyuncs.com/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://coding.dashscope.aliyuncs.com/apps/anthropic"],
            },
        ],
        "xiaomi-token-plan" => &[
            ProviderConnection {
                preset_id: "xiaomi-token-plan",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://token-plan-cn.xiaomimimo.com/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://token-plan-cn.xiaomimimo.com/anthropic"],
            },
        ],
        "kimi-code" => &[
            ProviderConnection {
                preset_id: "kimi-code",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://api.kimi.com/coding/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://api.kimi.com/coding"],
            },
        ],
        // https://cloud.tencent.com/document/product/1823/135874
        "tencent-tokenhub" => &[
            ProviderConnection {
                preset_id: "tencent-tokenhub",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://tokenhub.tencentmaas.com/v1"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://tokenhub.tencentmaas.com"],
            },
        ],
        "tencent-token-plan" => &[
            ProviderConnection {
                preset_id: "tencent-token-plan",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://tokenhub.tencentmaas.com/plan/v3"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://tokenhub.tencentmaas.com/plan/anthropic"],
            },
        ],
        "tencent-coding" => &[
            ProviderConnection {
                preset_id: "tencent-coding",
                provider_type: ProviderType::OpenAi,
                base_urls: &["https://api.lkeap.cloud.tencent.com/coding/v3"],
            },
            ProviderConnection {
                preset_id: "anthropic-compatible",
                provider_type: ProviderType::Anthropic,
                base_urls: &["https://api.lkeap.cloud.tencent.com/coding/anthropic"],
            },
        ],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn vendor_connections_use_existing_protocols_and_pair_the_same_plans() {
        for vendor in PRESETS
            .iter()
            .map(|preset| preset.id)
            .filter(|id| !connections(id).is_empty())
        {
            let options = connections(vendor);
            assert_eq!(options.len(), 2);
            assert_eq!(
                options[0].base_urls.first().copied(),
                preset(vendor).unwrap().default_base_url
            );
            for option in options {
                assert_eq!(
                    preset(option.preset_id).unwrap().provider_type,
                    option.provider_type
                );
                assert_eq!(option.base_urls.len(), options[0].base_urls.len());
            }
            for (openai, anthropic) in options[0].base_urls.iter().zip(options[1].base_urls) {
                assert_eq!(openai.split('/').nth(2), anthropic.split('/').nth(2));
                // Zhipu documents a shared Anthropic path: the key selects the plan.
                for plan in ["/coding", "/token", "token-plan."] {
                    if vendor == "zhipu-coding" && plan == "/coding" {
                        continue;
                    }
                    assert_eq!(openai.contains(plan), anthropic.contains(plan));
                }
            }
        }
        assert!(connections("unknown").is_empty());
        assert!(connections("anthropic").is_empty());
    }

    /// The curated vendor set and 2 generic compatible presets must
    /// all be present and resolvable by id.
    #[test]
    fn registry_covers_the_curated_vendors() {
        assert!(
            PRESETS.len() >= 18,
            "expected the curated vendor set (>=18), got {}",
            PRESETS.len()
        );
        for id in [
            "atomgit",
            "aliyun",
            "aliyun-token-plan",
            "aliyun-coding",
            "xiaomi-token-plan",
            "kimi-code",
            "tencent-tokenhub",
            "tencent-token-plan",
            "tencent-coding",
            "volcengine",
            "xiaomi-mimo",
            "deepseek",
            "longcat",
            "zhipu",
            "zhipu-coding",
            "moonshot",
            "minimax",
            "siliconflow",
            "openrouter",
            "opencode",
            "taotoken",
            "openai",
            "anthropic",
            "ollama",
            "openai-compatible",
            "anthropic-compatible",
        ] {
            assert!(preset(id).is_some(), "missing preset: {id}");
        }
    }

    #[test]
    fn deepseek_native_is_opt_in() {
        assert_eq!(preset("deepseek").unwrap().provider_type.wire(), "openai");
        let native = preset("deepseek-messages").unwrap();
        assert_eq!(native.provider_type.wire(), "deepseek-messages");
        assert_eq!(native.api_key_env, Some("DEEPSEEK_API_KEY"));
    }

    #[test]
    fn preset_ids_are_unique() {
        let mut seen = HashSet::new();
        for p in PRESETS {
            assert!(seen.insert(p.id), "duplicate preset id: {}", p.id);
        }
    }

    #[test]
    fn zhipu_variants_split_token_and_coding_endpoints() {
        // The token provider keeps the `/api/paas/v4` base; the coding-plan
        // provider is a distinct preset on `/api/coding/paas/v4`, sharing the
        // same OpenAI-compatible type and `ZHIPUAI_API_KEY`.
        let token = preset("zhipu").expect("zhipu preset");
        assert_eq!(
            token.default_base_url,
            Some("https://open.bigmodel.cn/api/paas/v4")
        );

        let coding = preset("zhipu-coding").expect("zhipu-coding preset");
        assert_eq!(coding.display_name, "Zhipu AI Coding Plan");
        assert_eq!(coding.provider_type, ProviderType::OpenAi);
        assert_eq!(
            coding.default_base_url,
            Some("https://open.bigmodel.cn/api/coding/paas/v4")
        );
        assert_eq!(
            coding.api_key_env, token.api_key_env,
            "same ZHIPUAI_API_KEY"
        );
    }

    #[test]
    fn subscription_presets_keep_their_credential_and_billing_boundaries() {
        let minimax = preset("minimax-token-plan").unwrap();
        assert_eq!(minimax.default_base_url, Some("https://api.minimax.cn/v1"));
        assert_ne!(minimax.api_key_env, preset("minimax").unwrap().api_key_env);
        let ark = preset("volcengine-coding").unwrap();
        assert_eq!(
            ark.default_base_url,
            Some("https://ark.cn-beijing.volces.com/api/coding/v3")
        );
        assert_ne!(ark.api_key_env, preset("volcengine").unwrap().api_key_env);
        let additions = [
            "aliyun-token-plan",
            "aliyun-coding",
            "xiaomi-token-plan",
            "kimi-code",
            "tencent-token-plan",
            "tencent-coding",
            "tencent-tokenhub",
        ]
        .map(|id| preset(id).unwrap());
        let mut keys = HashSet::new();
        for account in additions {
            assert_eq!(connections(account.id).len(), 2);
            assert!(
                keys.insert(account.api_key_env.unwrap()),
                "distinct product credentials"
            );
            for ordinary in ["aliyun", "xiaomi-mimo", "moonshot"] {
                assert_ne!(account.api_key_env, preset(ordinary).unwrap().api_key_env);
            }
        }
        for subscription in [minimax, ark].into_iter().chain(additions) {
            assert_eq!(subscription.provider_type, ProviderType::OpenAi);
            assert!(
                !crate::config::is_codingplan_provider_name(subscription.id),
                "user-owned API accounts, not the /login gateway"
            );
        }
    }

    #[test]
    fn taotoken_uses_its_openai_compatible_endpoint() {
        let taotoken = preset("taotoken").expect("taotoken preset");
        assert_eq!(taotoken.display_name, "TaoToken");
        assert_eq!(taotoken.provider_type, ProviderType::OpenAi);
        assert_eq!(
            taotoken.default_base_url,
            Some("https://taotoken.net/api/v1")
        );
        assert_eq!(taotoken.auth_kind, AuthKind::ApiKey);
        assert_eq!(taotoken.model_source, ModelSource::Manual);
    }

    #[test]
    fn opencode_uses_its_openai_compatible_endpoint() {
        let opencode = preset("opencode").expect("opencode preset");
        assert_eq!(opencode.display_name, "OpenCode Zen (OpenAI-compatible)");
        assert_eq!(opencode.provider_type, ProviderType::OpenAi);
        assert_eq!(
            opencode.default_base_url,
            Some("https://opencode.ai/zen/v1")
        );
        assert_eq!(opencode.auth_kind, AuthKind::ApiKey);
        assert_eq!(opencode.api_key_env, Some("OPENCODE_API_KEY"));
        assert_eq!(opencode.model_source, ModelSource::Manual);
    }

    #[test]
    fn longcat_uses_its_openai_compatible_endpoint() {
        let longcat = preset("longcat").expect("longcat preset");
        assert_eq!(longcat.display_name, "LongCat");
        assert_eq!(longcat.provider_type, ProviderType::OpenAi);
        assert_eq!(
            longcat.default_base_url,
            Some("https://api.longcat.chat/openai/v1")
        );
        assert_eq!(longcat.auth_kind, AuthKind::ApiKey);
        assert_eq!(longcat.api_key_env, Some("LONGCAT_API_KEY"));
        assert_eq!(longcat.model_source, ModelSource::DiscoveryApi);
    }

    #[test]
    fn every_preset_has_required_stable_fields() {
        for p in PRESETS {
            assert!(!p.id.is_empty(), "empty id");
            assert!(
                !p.display_name.is_empty(),
                "empty display_name for {}",
                p.id
            );
            // Concrete hosted vendors ship a default base_url. The generic
            // `*-compatible` presets legitimately leave it unset (the user
            // fills in the endpoint on the custom row).
            let endpoint_optional = matches!(p.id, "openai-compatible" | "anthropic-compatible");
            if !endpoint_optional {
                assert!(
                    p.default_base_url.is_some(),
                    "{} must ship a default base_url",
                    p.id
                );
            }
            // Ollama is keyless local; every hosted vendor here uses an API key
            // (OAuth presets are deferred with GitHub Copilot).
            match p.provider_type {
                ProviderType::Ollama => assert_eq!(p.auth_kind, AuthKind::None, "{}", p.id),
                _ => assert_eq!(p.auth_kind, AuthKind::ApiKey, "{}", p.id),
            }
        }
    }

    #[test]
    fn lookup_by_id_returns_the_matching_preset() {
        let ds = preset("deepseek").expect("deepseek preset");
        assert_eq!(ds.provider_type, ProviderType::OpenAi);
        assert_eq!(ds.provider_type.wire(), "openai");
        assert!(
            ds.default_base_url.unwrap().contains("deepseek"),
            "deepseek base_url looks wrong: {:?}",
            ds.default_base_url
        );
        let an = preset("anthropic").expect("anthropic preset");
        assert_eq!(an.provider_type.wire(), "anthropic");
    }

    #[test]
    fn unknown_id_falls_back_to_openai_compatible() {
        let p = preset_or_compatible("some-unlisted-vendor");
        assert_eq!(p.id, "openai-compatible");
        assert_eq!(p.provider_type, ProviderType::OpenAi);
        assert!(p.default_base_url.is_none());
        // A known id resolves to itself, not the fallback.
        assert_eq!(preset_or_compatible("deepseek").id, "deepseek");
    }
}
