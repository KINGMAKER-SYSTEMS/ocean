//! The one table of model facts: names, context window, reply length, thinking
//! levels, pictures, prompt caching and price.
//!
//! [`NAMED_MODELS`] has a row for each hosted model that Ocean knows by name, and
//! [`model_facts`] also answers for any other id. The menu, the resolver, the
//! encoders and the agent all read them from here, so a new model is one new row.

use serde::{Deserialize, Serialize};

use crate::{
    discovered_codex_model, normalize_model_id, openai_uses_responses, ListedModel, PriceChange,
    ProviderId,
};
use PromptCache::{Automatic, Keyed, Marked, Unknown};
use ThinkingLevel::{High, Low, Max, Medium, Minimal, Off, Xhigh};

/// How much a model thinks before it answers, from least to most.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    #[default]
    Off,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ThinkingLevel {
    pub const ALL: [Self; 7] = [Off, Minimal, Low, Medium, High, Xhigh, Max];

    /// The name in settings, on Ocean's API and in most providers' requests.
    pub const fn as_str(self) -> &'static str {
        match self {
            Off => "off",
            Minimal => "minimal",
            Low => "low",
            Medium => "medium",
            High => "high",
            Xhigh => "xhigh",
            Max => "max",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|level| level.as_str() == name)
    }
}

/// The thinking levels that a model tells apart. Each one changes the request,
/// so a client can offer exactly these. `Off` is among them only when the model
/// can stop thinking. The set is empty when a request cannot steer the thinking.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct ThinkingLevels(u8);

impl ThinkingLevels {
    pub const fn new(levels: &[ThinkingLevel]) -> Self {
        let mut set = Self(0);
        let mut next = 0;
        while next < levels.len() {
            set = set.with(levels[next]);
            next += 1;
        }
        set
    }

    pub const fn with(self, level: ThinkingLevel) -> Self {
        Self(self.0 | 1 << level as u8)
    }

    pub const fn contains(self, level: ThinkingLevel) -> bool {
        self.0 & (1 << level as u8) != 0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = ThinkingLevel> {
        ThinkingLevel::ALL
            .into_iter()
            .filter(move |level| self.contains(*level))
    }

    pub fn names(self) -> Vec<String> {
        self.iter().map(|level| level.as_str().into()).collect()
    }

    /// The level to request when `wanted` was chosen, which can be one that
    /// another model has: the next level up, else the highest. `Off` is the lowest
    /// level of a model that cannot stop thinking. `None` when there is nothing
    /// to request.
    pub fn nearest(self, wanted: ThinkingLevel) -> Option<ThinkingLevel> {
        if wanted == Off {
            return self.iter().next();
        }
        self.iter()
            .find(|level| *level >= wanted)
            .or_else(|| self.iter().last().filter(|level| *level != Off))
    }
}

impl FromIterator<ThinkingLevel> for ThinkingLevels {
    fn from_iter<I: IntoIterator<Item = ThinkingLevel>>(levels: I) -> Self {
        levels.into_iter().fold(Self::default(), Self::with)
    }
}

impl std::fmt::Debug for ThinkingLevels {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

/// What makes a provider cache a prompt that a chat repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PromptCache {
    /// Not known, so Ocean sends nothing for it.
    Unknown,
    /// The provider does it without being asked.
    Automatic,
    /// As [`Self::Automatic`], and a key of the chat in each request leads to
    /// the server that holds its prompt.
    Keyed,
    /// It caches up to the places that the request marks.
    Marked,
}

/// What the provider's API charges, in US dollars per million tokens. A
/// subscription does not bill by token: there it says what the same work would
/// have cost.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Price {
    pub input: f64,
    /// Prompt tokens read from the cache.
    pub cached_input: f64,
    /// Prompt tokens written to the cache for its shortest lifetime. Where a
    /// provider charges nothing extra, this is the price of `input`.
    pub cache_write: f64,
    pub output: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_prompt: Option<LongPrompt>,
    #[serde(skip)]
    pub changes: Option<PriceChange>,
    /// `None` for a price that a gateway lists itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<PriceSource>,
}

/// Where Ocean has the prices of a provider from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PriceSource {
    /// The provider's own page.
    pub page: &'static str,
    pub read_on: &'static str,
}

/// The page with the prices of `provider`'s rows, and the day it was read. Whoever
/// changes a price reads the whole page and moves the day: a request keeps the day
/// of the price it was counted with.
const fn price_source(provider: &ProviderId) -> Option<PriceSource> {
    let (page, read_on) = match provider {
        ProviderId::DeepSeek => (
            "https://api-docs.deepseek.com/quick_start/pricing",
            "2026-12-25",
        ),
        ProviderId::OpenAi | ProviderId::OpenAiCodex => (
            "https://developers.openai.com/api/docs/pricing",
            "2026-12-25",
        ),
        ProviderId::ClaudeCode => (
            "https://platform.claude.com/docs/en/about-claude/pricing",
            "2026-12-25",
        ),
        ProviderId::MiniMax => (
            "https://platform.minimax.io/docs/pricing/overview",
            "2026-12-25",
        ),
        ProviderId::Kimi | ProviderId::KimiCoding => {
            ("https://platform.kimi.ai/docs/pricing/chat", "2026-12-25")
        }
        ProviderId::Glm => ("https://docs.z.ai/guides/overview/pricing", "2026-12-25"),
        ProviderId::Google => ("https://aistudio.google.com/docs/pricing", "2026-12-25"),
        ProviderId::Xai | ProviderId::Grok => {
            ("https://docs.grok.com/developers/pricing", "2026-12-25")
        }
        _ => return None,
    };
    Some(PriceSource { page, read_on })
}

/// The higher rate of a whole request whose prompt is long.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct LongPrompt {
    /// The rate holds for a prompt of more tokens than this, cached ones
    /// included.
    pub above: u32,
    /// Multiplies the three prices of the prompt.
    pub input_factor: f64,
    pub output_factor: f64,
}

const fn usd(input: f64, cached_input: f64, cache_write: f64, output: f64) -> Price {
    Price {
        input,
        cached_input,
        cache_write,
        output,
        long_prompt: None,
        changes: None,
        source: None,
    }
}

impl Price {
    const fn above(self, above: u32, input_factor: f64, output_factor: f64) -> Self {
        Self {
            long_prompt: Some(LongPrompt {
                above,
                input_factor,
                output_factor,
            }),
            ..self
        }
    }

    const fn changing(self, changes: PriceChange) -> Self {
        Self {
            changes: Some(changes),
            ..self
        }
    }
}

/// What one model can do and what it costs.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct ModelFacts {
    pub context_window: u32,
    /// The room to keep free for a reply: the length that the provider grants
    /// when a request names none, not the longest possible one. DeepSeek allows
    /// 393,216 tokens, and keeping that free would give up 38% of the window for
    /// replies that never come.
    pub max_output_tokens: u32,
    #[serde(skip)]
    pub thinking: ThinkingLevels,
    /// Whether the model takes pictures. A model that takes none refuses every
    /// later request of a chat that holds one, so in doubt this is false.
    pub images: bool,
    pub cache: PromptCache,
    /// `None` when no price is known, which does not mean free.
    pub price: Option<Price>,
}

const fn facts(context_window: u32, max_output_tokens: u32, cache: PromptCache) -> ModelFacts {
    ModelFacts {
        context_window,
        max_output_tokens,
        thinking: ThinkingLevels::new(&[]),
        images: false,
        cache,
        price: None,
    }
}

impl ModelFacts {
    const fn window(self, context_window: u32) -> Self {
        Self {
            context_window,
            ..self
        }
    }

    const fn reply(self, max_output_tokens: u32) -> Self {
        Self {
            max_output_tokens,
            ..self
        }
    }

    const fn thinks(self, levels: &[ThinkingLevel]) -> Self {
        Self {
            thinking: ThinkingLevels::new(levels),
            ..self
        }
    }

    const fn can_stop_thinking(self) -> Self {
        Self {
            thinking: self.thinking.with(Off),
            ..self
        }
    }

    const fn images(self, images: bool) -> Self {
        Self { images, ..self }
    }

    const fn costs(self, price: Price) -> Self {
        Self {
            price: Some(price),
            ..self
        }
    }

    /// These facts, with what the provider's own list says in their place.
    pub fn listed_as(self, listed: &ListedModel) -> Self {
        let mut facts = Self {
            thinking: listed.thinking.unwrap_or(self.thinking),
            images: listed.images.unwrap_or(self.images),
            price: listed.price.or(self.price),
            ..self
        };
        // A list states the longest reply, not the one to plan with.
        if let Some(longest) = listed.longest_reply {
            facts.max_output_tokens = longest.min(facts.max_output_tokens);
        }
        if let Some(window) = listed.context_window.filter(|window| *window > 1) {
            facts.context_window = window;
            // A small window still has to hold the question.
            if window <= facts.max_output_tokens {
                facts.max_output_tokens = window / 2;
            }
        }
        facts
    }
}

const LOW_TO_HIGH: &[ThinkingLevel] = &[Low, Medium, High];
const LOW_TO_XHIGH: &[ThinkingLevel] = &[Low, Medium, High, Xhigh];
const LOW_TO_MAX: &[ThinkingLevel] = &[Low, Medium, High, Xhigh, Max];
const LOW_HIGH_MAX: &[ThinkingLevel] = &[Low, High, Max];

// What the models of a family share. A row states only what is its own, and an
// id without a row gets the newest family of its provider.
const LOCAL: ModelFacts = facts(16_384, 2_048, Unknown);
/// How much of a chat Ocean hands to a CLI, which manages the window of its model
/// itself.
const NATIVE_CLI: ModelFacts = facts(200_000, 16_384, Unknown);
const ANTIGRAVITY: ModelFacts = facts(1_000_000, 65_536, Unknown);
const DEEPSEEK: ModelFacts = facts(1_000_000, 65_536, Automatic)
    .thinks(LOW_HIGH_MAX)
    .can_stop_thinking();
/// On a Codex plan, which gives most models a smaller window than
/// [`GPT_API_WINDOW`].
const GPT: ModelFacts = facts(272_000, 128_000, Keyed)
    .thinks(LOW_TO_MAX)
    .images(true);
const GPT_API_WINDOW: u32 = 1_050_000;
/// The GPT-5 models before 5.4, and the smaller ones of 5.4.
const GPT_5_API_WINDOW: u32 = 400_000;
/// The GPT-5 models before 5.6.
const GPT_5: ModelFacts = GPT.thinks(LOW_TO_XHIGH).can_stop_thinking();
/// The pro models of the API take no lower level and give no cache discount.
const GPT_5_PRO: ModelFacts = GPT.thinks(&[Medium, High, Xhigh]);
const GPT_4: ModelFacts = facts(128_000, 16_384, Keyed).images(true);
const CLAUDE: ModelFacts = facts(1_000_000, 128_000, Marked)
    .thinks(LOW_TO_MAX)
    .images(true);
/// Claude models that take a thinking budget instead of an effort.
const CLAUDE_WITH_BUDGET: ModelFacts = CLAUDE
    .thinks(&[Minimal, Low, Medium, High, Xhigh])
    .can_stop_thinking();
const MINIMAX: ModelFacts = facts(1_000_000, 131_072, Automatic)
    .thinks(LOW_TO_MAX)
    .images(true);
const KIMI: ModelFacts = facts(1_048_576, 131_072, Keyed)
    .thinks(LOW_HIGH_MAX)
    .images(true);
/// Moonshot publishes no reply length for K2, nor Z.AI for GLM 4.5: their
/// 32,768 is Ocean's own number.
const KIMI_K2: ModelFacts = facts(262_144, 32_768, Keyed);
const GLM: ModelFacts = facts(1_000_000, 65_536, Automatic).thinks(LOW_HIGH_MAX);
/// The GLM models before 5.2 have a switch for thinking and no effort.
const GLM_WITH_SWITCH: ModelFacts = facts(200_000, 65_536, Automatic).can_stop_thinking();
const GLM_4_5: ModelFacts = GLM_WITH_SWITCH.window(128_000).reply(32_768);
/// The `thinkingLevel` that every Gemini model takes. Google refuses a level that
/// it does not list for a model, so a row names the others.
const GEMINI: ModelFacts = facts(1_048_576, 65_536, Automatic)
    .thinks(LOW_TO_HIGH)
    .images(true);
const GROK: ModelFacts = facts(500_000, 128_000, Keyed)
    .thinks(LOW_TO_XHIGH)
    .images(true);

/// OpenAI's prices since GPT-5.4, which rise for a long prompt.
const fn gpt_usd(input: f64, cached_input: f64, cache_write: f64, output: f64) -> Price {
    usd(input, cached_input, cache_write, output).above(272_000, 2.0, 1.5)
}

/// xAI's prices, which rise when the prompt reaches 200,000 tokens.
const fn grok_usd(input: f64, cached_input: f64, output: f64) -> Price {
    usd(input, cached_input, input, output).above(199_999, 2.0, 2.0)
}

// Models that two providers reach.
const GROK_4_7: Price = grok_usd(2.0, 0.50, 6.0);
const GROK_4_6: Price = GROK_4_7;
const GROK_4_5: Price = grok_usd(2.0, 0.30, 6.0);
const KIMI_K3_1_PRO: Price = usd(2.0, 0.20, 2.0, 10.0);
const KIMI_K3_1_PRO_HIGHSPEED: Price = usd(4.0, 0.20, 4.0, 20.0);
const KIMI_K3: Price = usd(3.0, 0.30, 3.0, 15.0);

/// A hosted model this build knows by name.
pub(crate) struct NamedModel {
    /// What the provider is sent, and what clients show as the current model.
    pub id: &'static str,
    /// Menu text. A model without one is off the menu but still runs, for the
    /// sessions and settings that name it.
    pub label: Option<&'static str>,
    /// Other names of the same model.
    pub aliases: &'static [&'static str],
    /// Ids of models that their provider shut down and named this one, or its
    /// family, as the successor of.
    pub replaces: &'static [&'static str],
    /// Whether the bare name means another provider's model or none at all, so
    /// that only `provider/id` selects this one.
    pub needs_provider: bool,
    pub facts: ModelFacts,
}

const fn on_menu(
    id: &'static str,
    label: &'static str,
    aliases: &'static [&'static str],
    facts: ModelFacts,
) -> NamedModel {
    NamedModel {
        id,
        label: Some(label),
        aliases,
        replaces: &[],
        needs_provider: false,
        facts,
    }
}

const fn off_menu(
    id: &'static str,
    aliases: &'static [&'static str],
    facts: ModelFacts,
) -> NamedModel {
    NamedModel {
        id,
        label: None,
        aliases,
        replaces: &[],
        needs_provider: false,
        facts,
    }
}

/// A model that only `provider/id` selects.
const fn qualified(id: &'static str, label: Option<&'static str>, facts: ModelFacts) -> NamedModel {
    NamedModel {
        id,
        label,
        aliases: &[],
        replaces: &[],
        needs_provider: true,
        facts,
    }
}

impl NamedModel {
    const fn replacing(self, replaces: &'static [&'static str]) -> Self {
        Self { replaces, ..self }
    }

    /// Everything that selects this model beside its id.
    pub fn other_names(&self) -> impl Iterator<Item = &'static str> {
        self.aliases.iter().chain(self.replaces).copied()
    }

    /// Whether `name` is the id of a model whose place this one took.
    pub fn took_the_place_of(&self, name: &str) -> bool {
        self.replaces.iter().any(|old| same_name(old, name))
    }
}

/// Every hosted model Ocean knows by name, in menu order. This is the only
/// list of names: the menu, the resolver and session pins all read it.
///
/// An id that its provider shut down goes to `replacing` of the model that took
/// its place, so sessions and settings that hold it keep running, and a turn that
/// must have the model it names is refused. Where the provider itself still
/// answers the id with a newer model, the id is an alias of that one.
///
/// Limits and levels are from the page named at each provider, read on 2026-12-23,
/// and prices from its [`price_source`].
pub(crate) static NAMED_MODELS: &[(ProviderId, &[NamedModel])] = &[
    (
        ProviderId::Grok,
        &[
            on_menu(
                "grok-4.7",
                "Grok 4.7",
                &["grok", "grok-auto"],
                NATIVE_CLI.thinks(LOW_TO_XHIGH).costs(GROK_4_7),
            ),
            on_menu(
                "grok-4.7-build-fast",
                "Grok 4.7 Build Fast",
                &[],
                NATIVE_CLI,
            ),
            on_menu(
                "grok-4.6",
                "Grok 4.6",
                &[],
                NATIVE_CLI.thinks(LOW_TO_XHIGH).costs(GROK_4_6),
            ),
            on_menu(
                "grok-4.5",
                "Grok 4.5",
                &[],
                NATIVE_CLI.thinks(LOW_TO_HIGH).costs(GROK_4_5),
            ),
        ],
    ),
    // Cursor and Antigravity both call their model `auto`. A bare `auto` is
    // Cursor's, which comes first.
    (
        ProviderId::Cursor,
        &[on_menu(
            "auto",
            "Cursor",
            &["cursor", "cursor-auto"],
            NATIVE_CLI,
        )],
    ),
    (
        ProviderId::Antigravity,
        &[on_menu(
            "auto",
            "Antigravity",
            &["antigravity", "antigravity-auto"],
            ANTIGRAVITY.thinks(LOW_TO_MAX).can_stop_thinking(),
        )],
    ),
    // https://api-docs.deepseek.com/quick_start/pricing. The prices are the ones off
    // peak.
    (
        ProviderId::DeepSeek,
        &[
            on_menu(
                "deepseek-v4-pro",
                "DeepSeek V4 Pro",
                &["deepseek-pro", "v4-pro"],
                DEEPSEEK.costs(usd(0.66, 0.022, 0.66, 1.98).changing(PriceChange::DeepSeekPeak)),
            ),
            on_menu(
                "deepseek-flash",
                "DeepSeek V4.1 Flash",
                &[
                    // A bare provider name means the cheap model: pro must be
                    // asked for by name.
                    "deepseek",
                    "deepseek-v4",
                    "deepseek-v4.1-flash",
                    // DeepSeek answers these two with V4.1 Flash itself.
                    "deepseek-v4-flash",
                    "deepseek-v4-flash-vision-exp",
                    "deepseek-pro-flash",
                ],
                DEEPSEEK
                    .images(true)
                    .costs(usd(0.15, 0.003, 0.15, 0.60).changing(PriceChange::DeepSeekPeak)),
            )
            .replacing(&["deepseek-chat", "deepseek-reasoner", "deepseek-r1"]),
        ],
    ),
    // Windows and levels on a Codex plan; the OpenAI API has the same models with
    // its own window. https://developers.openai.com/api/docs/models/all
    (
        ProviderId::OpenAiCodex,
        &[
            on_menu(
                "gpt-6.3-astra",
                "GPT-6.3 Astra",
                &[],
                GPT.costs(gpt_usd(8.0, 0.40, 10.0, 40.0)),
            ),
            // The replaced models are off OpenAI's plans, each on the successor
            // that it names (none for Spark). An API key keeps them: see the
            // OpenAI rows.
            on_menu(
                "gpt-6.2-sol",
                "GPT-6.2 Sol",
                &[],
                GPT.window(500_000).costs(gpt_usd(2.0, 0.10, 2.50, 10.0)),
            )
            .replacing(&["gpt-5.6-sol", "gpt-5.5", "gpt-5.3-codex-spark"]),
            on_menu(
                "gpt-6.2-astra",
                "GPT-6.2 Astra",
                &[],
                GPT.costs(gpt_usd(8.0, 0.40, 10.0, 40.0)),
            ),
            on_menu(
                "gpt-6.1-sol",
                "GPT-6.1 Sol",
                &[],
                GPT.window(500_000).costs(gpt_usd(2.0, 0.10, 2.50, 10.0)),
            ),
            on_menu(
                "gpt-6.1-terra",
                "GPT-6.1 Terra",
                &[],
                GPT.window(500_000)
                    .can_stop_thinking()
                    .costs(gpt_usd(1.0, 0.05, 1.25, 5.0)),
            )
            .replacing(&["gpt-5.6-terra"]),
            on_menu(
                "gpt-6-sol",
                "GPT-6 Sol",
                &[],
                GPT.can_stop_thinking()
                    .costs(gpt_usd(2.0, 0.20, 2.50, 10.0)),
            )
            .replacing(&["gpt-5.4"]),
            on_menu(
                "gpt-6-luna",
                "GPT-6 Luna",
                &[],
                GPT.can_stop_thinking()
                    .costs(gpt_usd(0.10, 0.01, 0.125, 0.50)),
            )
            .replacing(&["gpt-5.4-mini"]),
            on_menu(
                "gpt-6-astra",
                "GPT-6 Astra",
                &[],
                GPT.costs(gpt_usd(10.0, 1.0, 12.50, 50.0)),
            ),
            on_menu(
                "gpt-5.6-luna",
                "GPT-5.6 Luna",
                &[],
                GPT.can_stop_thinking()
                    .costs(gpt_usd(0.20, 0.02, 0.25, 1.20)),
            ),
            on_menu("gpt-reserve", "GPT-Reserve", &[], GPT),
            on_menu("codex-auto-review", "Codex Auto Review", &[], GPT),
        ],
    ),
    // What an API key has beside the models of a plan.
    (
        ProviderId::OpenAi,
        &[
            on_menu(
                "gpt-4o",
                "GPT-4o",
                &[],
                GPT_4.costs(usd(2.50, 1.25, 2.50, 10.0)),
            ),
            on_menu(
                "gpt-4o-mini",
                "GPT-4o Mini",
                &[],
                GPT_4.costs(usd(0.15, 0.075, 0.15, 0.60)),
            ),
            qualified(
                "gpt-5.6-sol",
                None,
                GPT.window(GPT_API_WINDOW)
                    .can_stop_thinking()
                    .costs(gpt_usd(5.0, 0.50, 6.25, 30.0)),
            ),
            qualified(
                "gpt-5.6-terra",
                None,
                GPT.window(GPT_API_WINDOW)
                    .can_stop_thinking()
                    .costs(gpt_usd(2.0, 0.20, 2.50, 12.0)),
            ),
            qualified(
                "gpt-5.5",
                None,
                GPT_5
                    .window(GPT_API_WINDOW)
                    .costs(gpt_usd(5.0, 0.50, 5.0, 30.0)),
            ),
            qualified(
                "gpt-5.4",
                None,
                GPT_5
                    .window(GPT_API_WINDOW)
                    .costs(gpt_usd(2.50, 0.25, 2.50, 15.0)),
            ),
            qualified(
                "gpt-5.4-mini",
                None,
                GPT_5
                    .window(GPT_5_API_WINDOW)
                    .costs(usd(0.75, 0.075, 0.75, 4.50)),
            ),
            qualified(
                "gpt-5.5-pro",
                None,
                GPT_5_PRO
                    .window(GPT_API_WINDOW)
                    .costs(gpt_usd(30.0, 30.0, 30.0, 180.0)),
            ),
            qualified(
                "gpt-5.4-pro",
                None,
                GPT_5_PRO
                    .window(GPT_API_WINDOW)
                    .costs(gpt_usd(30.0, 30.0, 30.0, 180.0)),
            ),
            qualified(
                "gpt-5.2-pro",
                None,
                GPT_5_PRO
                    .window(GPT_5_API_WINDOW)
                    .costs(usd(21.0, 21.0, 21.0, 168.0)),
            ),
            // OpenAI shuts 5.4 nano, 5.3 Codex and 5.1 down on 2027-04-01, and
            // the GPT-4 models on 2027-01-14.
            qualified(
                "gpt-5.4-nano",
                None,
                GPT_5
                    .window(GPT_5_API_WINDOW)
                    .costs(usd(0.20, 0.02, 0.20, 1.25)),
            ),
            qualified(
                "gpt-5.3-codex",
                None,
                GPT.window(GPT_5_API_WINDOW)
                    .thinks(LOW_TO_XHIGH)
                    .costs(usd(1.75, 0.175, 1.75, 14.0)),
            ),
            qualified(
                "gpt-5.2",
                None,
                GPT_5
                    .window(GPT_5_API_WINDOW)
                    .costs(usd(1.75, 0.175, 1.75, 14.0)),
            ),
            qualified(
                "gpt-5.1",
                None,
                GPT.window(GPT_5_API_WINDOW)
                    .thinks(LOW_TO_HIGH)
                    .can_stop_thinking()
                    .costs(usd(1.25, 0.125, 1.25, 10.0)),
            ),
            qualified(
                "gpt-4.1",
                None,
                GPT_4
                    .window(1_047_576)
                    .reply(32_768)
                    .costs(usd(2.0, 0.50, 2.0, 8.0)),
            ),
            qualified(
                "gpt-4.1-mini",
                None,
                GPT_4
                    .window(1_047_576)
                    .reply(32_768)
                    .costs(usd(0.40, 0.10, 0.40, 1.60)),
            ),
        ],
    ),
    // A Claude name without a provider uses the Claude Code login, and
    // `anthropic/<id>` an API key. A family name means its newest model.
    // https://platform.claude.com/docs/en/about-claude/models/overview
    (
        ProviderId::ClaudeCode,
        &[
            on_menu(
                "claude-fable-5-2",
                "Claude Fable 5.2",
                &["claude-fable", "cc-fable", "fable"],
                CLAUDE.costs(usd(8.0, 0.20, 10.0, 40.0)),
            ),
            on_menu(
                "claude-fable-5-1",
                "Claude Fable 5.1",
                &[],
                CLAUDE.costs(usd(10.0, 0.25, 12.50, 50.0)),
            ),
            on_menu(
                "claude-opus-5-6",
                "Claude Opus 5.6",
                &["claude-opus", "cc-opus", "opus"],
                CLAUDE.costs(usd(4.0, 0.20, 5.0, 20.0)),
            ),
            on_menu(
                "claude-sonnet-5-6",
                "Claude Sonnet 5.6",
                &["claude-sonnet", "cc-sonnet", "sonnet"],
                CLAUDE.costs(usd(2.0, 0.10, 2.50, 10.0)),
            ),
            on_menu(
                "claude-opus-5-5",
                "Claude Opus 5.5",
                &[],
                CLAUDE.costs(usd(4.0, 0.20, 5.0, 20.0)),
            ),
            on_menu(
                "claude-sonnet-5-5",
                "Claude Sonnet 5.5",
                &[],
                CLAUDE.can_stop_thinking().costs(usd(2.0, 0.10, 2.50, 10.0)),
            ),
            on_menu(
                "claude-haiku-5-5",
                "Claude Haiku 5.5",
                &["claude-haiku", "cc-haiku", "haiku"],
                CLAUDE
                    .can_stop_thinking()
                    .costs(usd(0.10, 0.01, 0.125, 0.50).above(100_000, 5.0, 5.0)),
            ),
            off_menu(
                "claude-fable-5",
                &[],
                CLAUDE.costs(usd(10.0, 1.0, 12.50, 50.0)),
            ),
            // It can stop thinking, but then it writes tool calls as text.
            off_menu(
                "claude-opus-5",
                &[],
                CLAUDE.costs(usd(5.0, 0.50, 6.25, 25.0)),
            ),
            off_menu(
                "claude-sonnet-5",
                &[],
                CLAUDE.can_stop_thinking().costs(usd(2.0, 0.20, 2.50, 10.0)),
            ),
            off_menu(
                "claude-opus-4-8",
                &[],
                CLAUDE.can_stop_thinking().costs(usd(5.0, 0.50, 6.25, 25.0)),
            ),
            off_menu(
                "claude-opus-4-7",
                &[],
                CLAUDE.can_stop_thinking().costs(usd(5.0, 0.50, 6.25, 25.0)),
            ),
            off_menu(
                "claude-sonnet-4-6",
                &[],
                CLAUDE_WITH_BUDGET.costs(usd(3.0, 0.30, 3.75, 15.0)),
            ),
            off_menu(
                "claude-haiku-4-5",
                &[],
                CLAUDE_WITH_BUDGET
                    .window(200_000)
                    .reply(64_000)
                    .costs(usd(1.0, 0.10, 1.25, 5.0)),
            ),
        ],
    ),
    // https://platform.minimax.io/docs/pricing/overview
    (
        ProviderId::MiniMax,
        &[
            on_menu(
                "MiniMax-M4",
                "MiniMax M4",
                &[],
                MINIMAX.costs(usd(0.80, 0.05, 0.80, 3.10)),
            ),
            on_menu(
                "MiniMax-M4-Highspeed",
                "MiniMax M4 Highspeed",
                &[],
                MINIMAX.costs(usd(1.60, 0.10, 1.60, 6.20)),
            ),
            // MiniMax shut the M2 family down on 2026-11-18 and moved its plans
            // to M3.1 Flash.
            on_menu(
                "MiniMax-M3.1-Flash",
                "MiniMax M3.1 Flash",
                &["minimax"],
                MINIMAX.costs(usd(0.15, 0.015, 0.15, 0.60)),
            )
            .replacing(&["minimax-m2", "minimax-m2.7"]),
            // A switch for thinking and no effort.
            on_menu(
                "MiniMax-M3",
                "MiniMax M3",
                &[],
                MINIMAX
                    .reply(65_536)
                    .thinks(&[Off])
                    .costs(usd(0.30, 0.06, 0.30, 1.20).above(512_000, 2.0, 2.0)),
            ),
        ],
    ),
    // https://www.kimi.com/code/docs/en/kimi-code/models.html. The prices are
    // those of the same models on the metered API.
    (
        ProviderId::KimiCoding,
        &[
            on_menu(
                "k3.1-pro",
                "Kimi K3.1 Pro",
                &["kimi-coding", "kimi-code"],
                KIMI.costs(KIMI_K3_1_PRO),
            ),
            on_menu(
                "k3.1-pro-highspeed",
                "Kimi K3.1 Pro Highspeed",
                &[],
                KIMI.costs(KIMI_K3_1_PRO_HIGHSPEED),
            ),
            on_menu(
                "k3.2-flash",
                "Kimi K3.2 Flash",
                &[],
                KIMI.costs(usd(0.30, 0.006, 0.30, 1.20)),
            ),
            on_menu("kimi-for-coding", "Kimi K2.8 Preview", &[], KIMI),
            on_menu(
                "kimi-for-coding-highspeed",
                "Kimi K2.7 Code Highspeed",
                &[],
                KIMI.window(262_144)
                    .thinks(&[])
                    .costs(usd(1.90, 0.38, 1.90, 8.0)),
            ),
            off_menu("k3", &[], KIMI.costs(KIMI_K3)),
            off_menu("k3-256k", &[], KIMI.window(262_144).costs(KIMI_K3)),
        ],
    ),
    // https://platform.kimi.ai/docs/models and https://platform.kimi.ai/docs/pricing/chat
    (
        ProviderId::Kimi,
        &[
            // The first K2 and moonshot-v1 models are gone.
            on_menu(
                "kimi-k3.1-pro",
                "Kimi K3.1 Pro",
                &["kimi"],
                KIMI.costs(KIMI_K3_1_PRO),
            )
            .replacing(&["kimi-k2", "moonshot-v1"]),
            on_menu(
                "kimi-k3.1-pro-highspeed",
                "Kimi K3.1 Pro Highspeed",
                &[],
                KIMI.costs(KIMI_K3_1_PRO_HIGHSPEED),
            ),
            on_menu("kimi-k3", "Kimi K3", &[], KIMI.costs(KIMI_K3)),
            // Moonshot retires it at the end of December 2026.
            off_menu("kimi-k2.6", &[], KIMI_K2.costs(usd(0.95, 0.16, 0.95, 4.0))),
        ],
    ),
    // https://docs.z.ai/guides/overview/pricing
    (
        ProviderId::Glm,
        &[
            on_menu(
                "glm-5.4",
                "GLM 5.4",
                &["glm"],
                GLM.images(true).costs(usd(1.40, 0.26, 1.40, 4.40)),
            ),
            on_menu(
                "glm-5.3-flash",
                "GLM 5.3 Flash",
                &[],
                GLM.images(true).costs(usd(0.15, 0.03, 0.15, 0.50)),
            ),
            on_menu(
                "glm-5.3",
                "GLM 5.3",
                &[],
                GLM.costs(usd(1.40, 0.26, 1.40, 4.40)),
            ),
            // The Coding Plan, whose address is the default, has only the
            // models above. The others need Z.AI's metered API. To GLM 5.2 `low`
            // and `medium` mean `high`.
            off_menu(
                "glm-5.2",
                &[],
                GLM.thinks(&[Off, High, Max])
                    .costs(usd(1.40, 0.26, 1.40, 4.40)),
            ),
            off_menu(
                "glm-5.1",
                &[],
                GLM_WITH_SWITCH.costs(usd(1.40, 0.26, 1.40, 4.40)),
            ),
            off_menu("glm-5-turbo", &[], GLM_WITH_SWITCH),
            off_menu(
                "glm-5",
                &[],
                GLM_WITH_SWITCH.costs(usd(1.0, 0.20, 1.0, 3.20)),
            ),
            off_menu(
                "glm-4.7",
                &[],
                GLM_WITH_SWITCH.costs(usd(0.60, 0.11, 0.60, 2.20)),
            ),
            off_menu(
                "glm-4.6",
                &[],
                GLM_WITH_SWITCH.costs(usd(0.60, 0.11, 0.60, 2.20)),
            ),
            off_menu("glm-4.5", &[], GLM_4_5.costs(usd(0.60, 0.11, 0.60, 2.20))),
            off_menu(
                "glm-4.5-air",
                &[],
                GLM_4_5.costs(usd(0.20, 0.03, 0.20, 1.10)),
            ),
            // Free of charge.
            off_menu("glm-4.5-flash", &[], GLM_4_5.costs(usd(0.0, 0.0, 0.0, 0.0))),
        ],
    ),
    // https://aistudio.google.com/docs/pricing. A Gemini 4 model charges extra for a
    // cache write from 2027-01-12 on, but Google does not report those tokens.
    (
        ProviderId::Google,
        &[
            on_menu(
                "gemini-4-neon",
                "Gemini 4 Neon",
                &[],
                GEMINI
                    .thinks(LOW_TO_XHIGH)
                    .costs(usd(3.0, 0.15, 3.75, 15.0)),
            ),
            on_menu(
                "gemini-4-hydrogen",
                "Gemini 4 Hydrogen",
                &["gemini"],
                GEMINI
                    .thinks(LOW_TO_XHIGH)
                    .costs(usd(1.50, 0.075, 1.875, 7.50)),
            ),
            // Google sends requests for Argon to Carbon.
            on_menu(
                "gemini-4-carbon",
                "Gemini 4 Carbon",
                &["gemini-4-argon"],
                GEMINI.costs(usd(4.0, 0.20, 5.0, 20.0)),
            ),
            on_menu(
                "gemini-helium",
                "Gemini Helium",
                &["gemini-4-helium"],
                GEMINI
                    .thinks(&[Minimal, Low, Medium, High, Xhigh])
                    .costs(usd(1.50, 0.075, 1.875, 7.50)),
            ),
            on_menu(
                "gemini-3.8-flash",
                "Gemini 3.8 Flash",
                &[],
                GEMINI.costs(usd(1.50, 0.15, 1.50, 7.50).changing(PriceChange::HalfIn2026)),
            ),
            // Google shut 2.0 Flash down on 2026-06-01 and names 3.6 Flash as
            // its replacement.
            off_menu(
                "gemini-3.6-flash",
                &[],
                GEMINI
                    .thinks(&[Minimal, Low, Medium, High])
                    .costs(usd(1.50, 0.15, 1.50, 7.50).changing(PriceChange::HalfIn2026)),
            )
            .replacing(&["gemini-2.0-flash"]),
        ],
    ),
    // The bare ids belong to the Grok CLI. https://docs.grok.com/developers/models
    (
        ProviderId::Xai,
        &[
            qualified("grok-4.7", Some("Grok 4.7"), GROK.costs(GROK_4_7)),
            qualified("grok-4.6", Some("Grok 4.6"), GROK.costs(GROK_4_6)),
            qualified(
                "grok-4.5",
                Some("Grok 4.5"),
                GROK.thinks(LOW_TO_HIGH).costs(GROK_4_5),
            ),
            qualified(
                "grok-4.3",
                Some("Grok 4.3"),
                GROK.window(1_000_000)
                    .thinks(&[Off, Low, Medium])
                    .costs(grok_usd(1.25, 0.20, 2.50)),
            ),
        ],
    ),
];

/// Whether two names differ only in case or in how they join words and
/// version numbers: "GLM 5.4", "glm_5_4" and "glm-5.4" are one name.
fn same_name(a: &str, b: &str) -> bool {
    fn folded(name: &str) -> impl Iterator<Item = u8> + '_ {
        name.bytes().map(|byte| match byte {
            b' ' | b'_' | b'.' => b'-',
            byte => byte.to_ascii_lowercase(),
        })
    }
    folded(a).eq(folded(b))
}

/// The model `name` stands for, among all hosted models or those of one
/// `provider`, with the provider that a name alone selects. An API key and a
/// subscription reach the same models of a vendor.
pub(crate) fn named_model(
    provider: Option<&str>,
    name: &str,
) -> Option<(&'static ProviderId, &'static NamedModel)> {
    // The older `claude-code-<model>` names mean the same models.
    let name = normalize_model_id(name).replacen("claude-code-", "claude-", 1);
    NAMED_MODELS
        .iter()
        .filter(|(owner, _)| match provider {
            None => true,
            Some("anthropic") => *owner == ProviderId::ClaudeCode,
            Some("openai" | "openai-chatgpt") => {
                matches!(owner, ProviderId::OpenAi | ProviderId::OpenAiCodex)
            }
            Some(provider) => owner.as_str() == provider,
        })
        .flat_map(|(owner, models)| models.iter().map(move |model| (owner, model)))
        .filter(|(_, model)| provider.is_some() || !model.needs_provider)
        .find(|(owner, model)| {
            // What the Codex plan retired, OpenAI may still serve.
            let retired_here = !matches!(
                (owner, provider),
                (ProviderId::OpenAiCodex, Some("openai" | "openai-chatgpt"))
            );
            same_name(model.id, &name)
                || model.aliases.iter().any(|alias| same_name(alias, &name))
                || (retired_here && model.took_the_place_of(&name))
        })
}

/// A model id without the release date that some providers put after it:
/// `claude-haiku-4-5-20251001` and `gpt-4o-2024-08-06` are the models without it.
pub fn undated(id: &str) -> &str {
    ["-YYYYMMDD", "-YYYY-MM-DD"]
        .iter()
        .find_map(|date| {
            let (name, end) = id.split_at_checked(id.len().checked_sub(date.len())?)?;
            let dated = end.bytes().zip(date.bytes()).all(|(byte, shape)| {
                if shape == b'-' {
                    byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            });
            (dated && !name.is_empty()).then_some(name)
        })
        .unwrap_or(id)
}

/// The facts of a model that has a row in the table, whatever its spelling and
/// with or without a release date. `None` for one that Ocean has never heard of.
pub fn named_model_facts(provider: &str, id: &str) -> Option<ModelFacts> {
    let (owner, model) = named_model(Some(provider), undated(id))?;
    let mut facts = model.facts;
    if let Some(price) = &mut facts.price {
        price.source = price_source(owner);
    }
    if *owner == ProviderId::OpenAiCodex && provider != "openai-codex" {
        facts = facts.window(GPT_API_WINDOW);
    }
    Some(facts)
}

/// What Ocean knows about `id` at `provider`. An id without a row counts as a
/// newer model than this build: it gets what the provider's newest models share,
/// without a price.
pub fn model_facts(provider: &str, id: &str) -> ModelFacts {
    if let Some(facts) = named_model_facts(provider, id) {
        return facts;
    }
    match provider {
        "openai-codex" => {
            let listed = discovered_codex_model(id).map(|found| found.listed);
            // The API may still name a model that left the plans.
            model_facts("openai-chatgpt", id)
                .window(GPT.context_window)
                .listed_as(&listed.unwrap_or_default())
        }
        "openai" if !openai_uses_responses(id) => GPT_4,
        "openai" | "openai-chatgpt" => unnamed_gpt(id),
        "anthropic" | "claude-code" => CLAUDE,
        "deepseek" => DEEPSEEK,
        "minimax" => MINIMAX,
        "kimi-coding" => KIMI,
        "kimi" if id.starts_with("kimi-k2") => KIMI_K2,
        "kimi" => KIMI.images(id.starts_with("kimi-k3")),
        "glm" if id.starts_with("glm-4.5") => GLM_4_5,
        "glm" if id.starts_with("glm-4") => GLM_WITH_SWITCH,
        "glm" => GLM,
        "google" => GEMINI,
        "xai" => GROK,
        "grok" | "cursor" => NATIVE_CLI,
        "antigravity" => ANTIGRAVITY,
        // Until the server itself has said what it serves.
        "ollama" => LOCAL.can_stop_thinking(),
        "llama-cpp" | "mesh" => LOCAL,
        "fake" => facts(1_000, 1_000, Unknown),
        // An OpenAI-compatible gateway.
        _ => facts(128_000, 16_384, Unknown),
    }
}

/// A model on the Responses API that has no row: it goes by its generation.
fn unnamed_gpt(id: &str) -> ModelFacts {
    let starts_with = |names: &[&str]| names.iter().any(|name| id.starts_with(name));
    let (facts, window) = if !starts_with(&["gpt-5"]) {
        (GPT, GPT_API_WINDOW)
    } else if starts_with(&["gpt-5.4", "gpt-5.5"]) {
        (GPT_5, GPT_API_WINDOW)
    } else if starts_with(&["gpt-5.6"]) {
        (GPT.can_stop_thinking(), GPT_API_WINDOW)
    } else {
        (GPT_5, GPT_5_API_WINDOW)
    };
    // The Codex CLI's catalog can be newer than this build. The window it gives
    // is the one on a plan.
    discovered_codex_model(id)
        .map_or(facts, |found| facts.listed_as(&found.listed))
        .window(window)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::with_codex_cache;

    fn facts_of(route: &str) -> ModelFacts {
        let (provider, id) = route.split_once('/').unwrap();
        model_facts(provider, id)
    }

    fn priced() -> impl Iterator<Item = (String, Price)> {
        NAMED_MODELS.iter().flat_map(|(provider, models)| {
            models.iter().filter_map(move |model| {
                let route = format!("{}/{}", provider.as_str(), model.id);
                Some((route, model.facts.price?))
            })
        })
    }

    #[test]
    fn a_level_has_one_name_everywhere() {
        for level in ThinkingLevel::ALL {
            assert_eq!(serde_json::json!(level), level.as_str());
            assert_eq!(ThinkingLevel::from_name(level.as_str()), Some(level));
        }
        assert_eq!(ThinkingLevel::from_name("ultra"), None);
    }

    #[test]
    fn a_level_that_a_model_lacks_becomes_the_nearest_one() {
        for (levels, wanted, requested) in [
            (&[Off, Low, High, Max][..], Off, Some(Off)),
            (&[Off, Low, High, Max], Minimal, Some(Low)),
            (&[Off, Low, High, Max], Medium, Some(High)),
            (&[Off, Low, High, Max], Xhigh, Some(Max)),
            // It cannot stop, so off is the least it can do.
            (&[Low, Medium, High], Off, Some(Low)),
            (&[Low, Medium, High], Max, Some(High)),
            // A switch alone knows no amount.
            (&[Off], Off, Some(Off)),
            (&[Off], High, None),
            (&[], Off, None),
            (&[], Max, None),
        ] {
            let found = ThinkingLevels::new(levels).nearest(wanted);
            assert_eq!(found, requested, "{wanted:?} of {levels:?}");
        }
    }

    #[test]
    fn thinking_levels_are_the_ones_each_model_takes() {
        with_codex_cache(None, || {
            for (routes, levels) in [
                (
                    &[
                        "openai-codex/gpt-6.3-astra",
                        "openai/gpt-6.1-sol",
                        "claude-code/claude-fable-5-1",
                        "claude-code/claude-opus-5-6",
                        "anthropic/claude-opus-5",
                        "minimax/MiniMax-M4",
                        "openai/gpt-7-sol",
                        "openai-codex/gpt-next",
                        "openai-chatgpt/gpt-next",
                    ][..],
                    &["low", "medium", "high", "xhigh", "max"][..],
                ),
                (
                    &[
                        "openai-chatgpt/gpt-6.1-terra",
                        "openai/gpt-5.6-sol",
                        "claude-code/claude-sonnet-5-5",
                        "claude-code/claude-haiku-5-5",
                        "anthropic/claude-opus-4-8",
                    ],
                    &["off", "low", "medium", "high", "xhigh", "max"],
                ),
                (
                    &["openai/gpt-5.5", "openai/gpt-5.4-mini"],
                    &["off", "low", "medium", "high", "xhigh"],
                ),
                (
                    &["openai/gpt-5.5-pro", "openai/gpt-5.2-pro"],
                    &["medium", "high", "xhigh"],
                ),
                (&["openai/gpt-5.1"], &["off", "low", "medium", "high"]),
                (
                    &["google/gemini-3.6-flash"],
                    &["minimal", "low", "medium", "high"],
                ),
                (
                    &[
                        "anthropic/claude-haiku-4-5",
                        "claude-code/claude-sonnet-4-6",
                    ],
                    &["off", "minimal", "low", "medium", "high", "xhigh"],
                ),
                (
                    &["deepseek/deepseek-v4-pro", "deepseek/deepseek-flash"],
                    &["off", "low", "high", "max"],
                ),
                (
                    &[
                        "glm/glm-5.4",
                        "glm/glm-5.3-flash",
                        "kimi/kimi-k3",
                        "kimi-coding/k3.1-pro",
                        "kimi-coding/kimi-for-coding",
                    ],
                    &["low", "high", "max"],
                ),
                (&["glm/glm-5.2"], &["off", "high", "max"]),
                // The levels of `agy --effort`.
                (
                    &["antigravity/auto"],
                    &["off", "low", "medium", "high", "xhigh", "max"],
                ),
                (
                    &[
                        "glm/glm-5.1",
                        "glm/glm-4.6",
                        "minimax/MiniMax-M3",
                        "ollama/qwen3:8b",
                    ],
                    &["off"],
                ),
                (
                    &["google/gemini-helium"],
                    &["minimal", "low", "medium", "high", "xhigh"],
                ),
                (
                    &["google/gemini-4-neon", "grok/grok-4.7", "xai/grok-4.7"],
                    &["low", "medium", "high", "xhigh"],
                ),
                (
                    &["google/gemini-4-carbon", "grok/grok-4.5", "xai/grok-4.5"],
                    &["low", "medium", "high"],
                ),
                (&["xai/grok-4.3"], &["off", "low", "medium"]),
                (
                    &[
                        "cursor/auto",
                        "antigravity/claude-opus-5-5",
                        "grok/grok-4.7-build-fast",
                        "openai/gpt-4o",
                        "openai/gpt-next",
                        "kimi/kimi-k2.6",
                        "kimi-coding/kimi-for-coding-highspeed",
                        "llama-cpp/model",
                        "openai-compatible/vendor/model",
                    ],
                    &[],
                ),
            ] {
                for route in routes {
                    assert_eq!(facts_of(route).thinking.names(), levels, "{route}");
                }
            }
        });
    }

    #[test]
    fn pictures_and_prompt_caching_are_the_providers_own() {
        for (route, images, cache) in [
            ("openai/gpt-6.3-astra", true, Keyed),
            ("anthropic/claude-opus-5-6", true, Marked),
            ("google/gemini-4-neon", true, Automatic),
            ("deepseek/deepseek-flash", true, Automatic),
            ("deepseek/deepseek-v4-pro", false, Automatic),
            ("glm/glm-5.4", true, Automatic),
            ("glm/glm-5.3", false, Automatic),
            ("kimi/kimi-k3.1-pro", true, Keyed),
            ("kimi/kimi-k2.6", false, Keyed),
            ("minimax/MiniMax-M4", true, Automatic),
            ("xai/grok-4.7", true, Keyed),
            ("ollama/llava", false, Unknown),
            ("openai-compatible/vendor/model", false, Unknown),
        ] {
            let facts = facts_of(route);
            assert_eq!((facts.images, facts.cache), (images, cache), "{route}");
        }
    }

    #[test]
    fn an_api_key_has_the_models_of_a_plan_with_its_own_window() {
        for id in ["gpt-6.3-astra", "gpt-6.2-sol", "gpt-6-luna"] {
            let plan = model_facts("openai-codex", id);
            for provider in ["openai", "openai-chatgpt"] {
                let expected = plan.window(GPT_API_WINDOW);
                assert_eq!(model_facts(provider, id), expected, "{provider}/{id}");
            }
        }
    }

    #[test]
    fn a_release_date_does_not_make_another_model() {
        for (dated, id) in [
            ("claude-haiku-4-5-20251001", "claude-haiku-4-5"),
            ("gpt-4o-2024-08-06", "gpt-4o"),
            ("gpt-4o", "gpt-4o"),
            ("model-2024-0806", "model-2024-0806"),
            ("model-12345678x", "model-12345678x"),
            ("-20251001", "-20251001"),
            ("modèle-20251001", "modèle"),
            ("é", "é"),
        ] {
            assert_eq!(undated(dated), id);
        }
        for (dated, id) in [
            ("anthropic/claude-haiku-4-5-20251001", "claude-haiku-4-5"),
            ("openai/gpt-5.4-mini-2026-03-17", "gpt-5.4-mini"),
        ] {
            let provider = dated.split_once('/').unwrap().0;
            assert_eq!(facts_of(dated), model_facts(provider, id), "{dated}");
        }
    }

    #[test]
    fn a_model_without_a_row_counts_as_a_newer_one() {
        with_codex_cache(None, || {
            for (unknown, newest) in [
                ("openai-codex/gpt-7", "openai-codex/gpt-6.3-astra"),
                ("openai/gpt-7", "openai/gpt-6.3-astra"),
                ("anthropic/claude-opus-7", "anthropic/claude-opus-5-6"),
                ("claude-code/claude-opus-7", "claude-code/claude-opus-5-6"),
                ("minimax/MiniMax-M9", "minimax/MiniMax-M4"),
                ("kimi/kimi-k3.9", "kimi/kimi-k3.1-pro"),
                ("glm/glm-9", "glm/glm-5.3"),
                ("deepseek/deepseek-v9", "deepseek/deepseek-v4-pro"),
                ("google/gemini-9", "google/gemini-4-carbon"),
            ] {
                let expected = ModelFacts {
                    price: None,
                    ..facts_of(newest)
                };
                assert_eq!(facts_of(unknown), expected, "{unknown}");
            }
        });
    }

    #[test]
    fn what_a_provider_lists_replaces_what_ocean_assumes() {
        let assumed = facts_of("openai-compatible/vendor/model");
        let read = |entry| assumed.listed_as(&ListedModel::read(&entry));
        assert_eq!(read(serde_json::json!({"id": "vendor/model"})), assumed);

        let listed = read(serde_json::json!({
            "context_length": 1_000_000,
            "top_provider": {"max_completion_tokens": 384_000},
            "architecture": {"input_modalities": ["text", "image"]},
            "reasoning": {"mandatory": true, "supported_efforts": ["high", "low"]},
            "pricing": {"prompt": "0.000001", "completion": "0.000002"},
        }));
        let expected = ModelFacts {
            context_window: 1_000_000,
            // The longest reply is no reason to keep more room free.
            max_output_tokens: assumed.max_output_tokens,
            thinking: ThinkingLevels::new(&[Low, High]),
            images: true,
            cache: Unknown,
            price: Some(usd(1.0, 1.0, 1.0, 2.0)),
        };
        assert_eq!(listed, expected);

        for (window, longest_reply, expected) in [
            (200_000, 8_192, (200_000, 8_192)),
            (16_384, 16_384, (16_384, 8_192)),
            (4_096, 0, (4_096, 2_048)),
            (1, 0, (128_000, 16_384)),
        ] {
            let facts = read(serde_json::json!({
                "context_window": window, "max_output_tokens": longest_reply,
            }));
            assert_eq!((facts.context_window, facts.max_output_tokens), expected);
        }
    }

    #[test]
    fn every_price_has_the_page_and_the_day_it_was_read() {
        for (route, _) in priced() {
            let source = facts_of(&route).price.unwrap().source;
            let source = source.unwrap_or_else(|| panic!("{route} has no source"));
            assert!(source.page.starts_with("https://"), "{route}");
            let day = source.read_on.parse::<chrono::NaiveDate>();
            assert!(day.is_ok(), "{route}: {}", source.read_on);
        }
    }

    #[test]
    fn every_price_is_plausible() {
        for (route, price) in priced() {
            assert!(price.cached_input <= price.input, "{route}");
            assert!(price.input <= price.cache_write, "{route}");
            assert!(price.input <= price.output, "{route}");
            if let Some(long) = price.long_prompt {
                assert!(long.above >= 100_000, "{route}");
                assert!(long.input_factor > 1.0, "{route}");
                assert!(long.output_factor > 1.0, "{route}");
            }
        }
    }

    /// A model without a price is one whose provider publishes none, not one
    /// that somebody forgot.
    #[test]
    fn every_named_model_has_a_price_unless_there_is_none() {
        let priced: Vec<String> = priced().map(|(route, _)| route).collect();
        let without: Vec<String> = NAMED_MODELS
            .iter()
            .flat_map(|(provider, models)| {
                let provider = provider.as_str();
                models
                    .iter()
                    .map(move |model| format!("{provider}/{}", model.id))
            })
            .filter(|route| !priced.contains(route))
            .collect();
        assert_eq!(
            without,
            [
                "grok/grok-4.7-build-fast",
                "cursor/auto",
                "antigravity/auto",
                "openai-codex/gpt-reserve",
                "openai-codex/codex-auto-review",
                "kimi-coding/kimi-for-coding",
                "glm/glm-5-turbo",
            ]
        );
    }
}
