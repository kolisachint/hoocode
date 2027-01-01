//! Which search provider `WebSearch` uses, from the user's settings.

use std::collections::BTreeMap;

use websearch::providers::Provider;

/// The user's search settings by key: `searchProvider`, `searchFallback`, `braveApiKey`,
/// `tavilyApiKey`, `searxngUrl`, `searxngApiKey`. The names are the webtools plugin's, so the
/// plugin's `pluginConfig.webtools` block works as it is.
#[derive(Clone, Default)]
pub struct SearchConfig(BTreeMap<String, String>);

impl SearchConfig {
    pub fn new(values: BTreeMap<String, String>) -> Self {
        Self(values)
    }

    /// A non-blank value, or `None`.
    fn get(&self, key: &str) -> Option<String> {
        self.0.get(key).filter(|v| !v.trim().is_empty()).cloned()
    }

    fn required(&self, key: &str) -> Result<String, String> {
        self.get(key)
            .ok_or_else(|| format!("search needs the `web.{key}` setting"))
    }

    fn named(&self, name: &str) -> Result<Provider, String> {
        let unknown = || format!("unknown search provider `{name}`");
        Ok(match Provider::parse_name(name).ok_or_else(unknown)? {
            "duckduckgo" => Provider::Duckduckgo,
            "brave" => Provider::Brave {
                api_key: self.required("braveApiKey")?,
            },
            "tavily" => Provider::Tavily {
                api_key: self.required("tavilyApiKey")?,
            },
            "searxng" => Provider::Searxng {
                base_url: self.required("searxngUrl")?,
                api_key: self.get("searxngApiKey"),
            },
            _ => return Err(unknown()),
        })
    }

    /// The primary provider: `searchProvider`, or keyless DuckDuckGo when unset.
    pub(crate) fn provider(&self) -> Result<Provider, String> {
        match self.get("searchProvider") {
            Some(name) => self.named(&name),
            None => Ok(Provider::Duckduckgo),
        }
    }

    /// The provider to try when the primary does not answer. One that is unset, `none`, the
    /// same as the primary or not usable is dropped: it is a safety net, not the request.
    pub(crate) fn fallback(&self, primary: &Provider) -> Option<Provider> {
        let name = self.get("searchFallback")?;
        if name.trim().eq_ignore_ascii_case("none") {
            return None;
        }
        self.named(&name)
            .ok()
            .filter(|p| p.label() != primary.label())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(pairs: &[(&str, &str)]) -> SearchConfig {
        SearchConfig::new(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
        )
    }

    #[test]
    fn search_needs_no_setup() {
        assert_eq!(config(&[]).provider().unwrap().label(), "duckduckgo");
        let blank = config(&[("searchProvider", " ")]);
        assert_eq!(blank.provider().unwrap().label(), "duckduckgo");
    }

    #[test]
    fn a_keyed_provider_without_its_key_names_the_setting() {
        let error = config(&[("searchProvider", "brave")])
            .provider()
            .unwrap_err();
        assert_eq!(error, "search needs the `web.braveApiKey` setting");
        assert!(config(&[("searchProvider", "altavista")])
            .provider()
            .is_err());
    }

    #[test]
    fn an_unusable_fallback_is_dropped() {
        let primary = Provider::Duckduckgo;
        for name in ["none", "duckduckgo", "brave", "nope"] {
            assert!(
                config(&[("searchFallback", name)])
                    .fallback(&primary)
                    .is_none(),
                "{name}"
            );
        }
        let usable = config(&[("searchFallback", "tavily"), ("tavilyApiKey", "k")]);
        assert_eq!(usable.fallback(&primary).unwrap().label(), "tavily");
    }
}
