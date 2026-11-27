//! CLI strings.
//!
//! English is the default because the tool is published; Czech is there for the
//! operator who wrote it, German and Spanish because they cost three lines each.
//! Machine-readable output (`--json`) is never translated — keys and profile
//! names are part of the contract.
//!
//! Selection order: `--lang xx` > `SO_LANG` > `en`.
//!
//! The locale is deliberately NOT consulted: a Czech desktop would otherwise
//! print Czech for everyone who never asked, and the published tool speaks
//! English by default.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lang {
    En,
    Cs,
    De,
    Es,
}

impl Lang {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "en" | "en_us" | "en_gb" => Some(Self::En),
            "cs" | "cz" | "cs_cz" => Some(Self::Cs),
            "de" | "de_de" => Some(Self::De),
            "es" | "es_es" => Some(Self::Es),
            _ => None,
        }
    }

    /// Parse the first two letters of a locale such as `cs_CZ.UTF-8`.
    fn from_locale(value: &str) -> Option<Self> {
        let head = value.split(['_', '.', '-']).next().unwrap_or("");
        Self::parse(head)
    }

    pub fn from_env_or_args(args: &[String]) -> Self {
        let mut i = 0;
        while i < args.len() {
            let arg = &args[i];
            let candidate = if arg == "--lang" || arg == "-L" {
                args.get(i + 1).map(String::as_str)
            } else {
                arg.strip_prefix("--lang=")
            };
            if let Some(lang) = candidate.and_then(Self::parse) {
                return lang;
            }
            i += 1;
        }
        for key in ["SO_LANG"] {
            if let Ok(value) = std::env::var(key) {
                if let Some(lang) = Self::from_locale(&value) {
                    return lang;
                }
            }
        }
        Self::En
    }
}

/// One translatable line. Keeping the keys in an enum means a missing
/// translation is a compile error, not a silent fallback to English.
#[derive(Debug, Clone, Copy)]
pub enum Msg {
    Cpu,
    Memory,
    Governor,
    Profile,
    Recommended,
    Available,
    None,
    NotApplicable,
    Usage,
    DetectHelp,
    JsonHelp,
    LangHelp,
}

pub fn text(lang: Lang, msg: Msg) -> &'static str {
    use Lang::*;
    use Msg::*;
    match (lang, msg) {
        (En, Cpu) => "cpu",
        (Cs, Cpu) => "procesor",
        (De, Cpu) => "CPU",
        (Es, Cpu) => "CPU",

        (En, Memory) => "memory",
        (Cs, Memory) => "paměť",
        (De, Memory) => "Speicher",
        (Es, Memory) => "memoria",

        (En, Governor) => "governor",
        (Cs, Governor) => "governor",
        (De, Governor) => "Governor",
        (Es, Governor) => "governor",

        (En, Profile) => "profile",
        (Cs, Profile) => "profil",
        (De, Profile) => "Profil",
        (Es, Profile) => "perfil",

        (En, Recommended) => "recommended",
        (Cs, Recommended) => "doporučeno",
        (De, Recommended) => "empfohlen",
        (Es, Recommended) => "recomendado",

        (En, Available) => "available",
        (Cs, Available) => "dostupné",
        (De, Available) => "verfügbar",
        (Es, Available) => "disponibles",

        (En, None) => "none",
        (Cs, None) => "žádné",
        (De, None) => "keine",
        (Es, None) => "ninguno",

        (En, NotApplicable) => "n/a",
        (Cs, NotApplicable) => "n/a",
        (De, NotApplicable) => "k. A.",
        (Es, NotApplicable) => "n/d",

        (En, Usage) => "usage: system-optimizerd [detect [--json]] [--lang en|cs|de|es]",
        (Cs, Usage) => "použití: system-optimizerd [detect [--json]] [--lang en|cs|de|es]",
        (De, Usage) => "Aufruf: system-optimizerd [detect [--json]] [--lang en|cs|de|es]",
        (Es, Usage) => "uso: system-optimizerd [detect [--json]] [--lang en|cs|de|es]",

        (En, DetectHelp) => "detect            probe the hardware and list capabilities",
        (Cs, DetectHelp) => "detect            prozkoumá hardware a vypíše schopnosti",
        (De, DetectHelp) => "detect            Hardware prüfen und Fähigkeiten auflisten",
        (Es, DetectHelp) => "detect            analiza el hardware y lista capacidades",

        (En, JsonHelp) => "--json            machine-readable output (never translated)",
        (Cs, JsonHelp) => "--json            strojový výstup (nikdy se nepřekládá)",
        (De, JsonHelp) => "--json            maschinenlesbare Ausgabe (wird nie übersetzt)",
        (Es, JsonHelp) => "--json            salida legible por máquina (nunca se traduce)",

        (En, LangHelp) => "--lang            output language: en, cs, de, es",
        (Cs, LangHelp) => "--lang            jazyk výstupu: en, cs, de, es",
        (De, LangHelp) => "--lang            Ausgabesprache: en, cs, de, es",
        (Es, LangHelp) => "--lang            idioma de salida: en, cs, de, es",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Msg; 12] = [
        Msg::Cpu,
        Msg::Memory,
        Msg::Governor,
        Msg::Profile,
        Msg::Recommended,
        Msg::Available,
        Msg::None,
        Msg::NotApplicable,
        Msg::Usage,
        Msg::DetectHelp,
        Msg::JsonHelp,
        Msg::LangHelp,
    ];

    #[test]
    fn every_message_exists_in_every_language() {
        for lang in [Lang::En, Lang::Cs, Lang::De, Lang::Es] {
            for msg in ALL {
                assert!(!text(lang, msg).trim().is_empty(), "{lang:?} {msg:?}");
            }
        }
    }

    #[test]
    fn locale_parsing() {
        assert_eq!(Lang::parse("cs"), Some(Lang::Cs));
        assert_eq!(Lang::parse("CZ"), Some(Lang::Cs));
        assert_eq!(Lang::parse("xx"), None);
        assert_eq!(Lang::from_locale("de_DE.UTF-8"), Some(Lang::De));
        assert_eq!(Lang::from_locale("es_ES"), Some(Lang::Es));
    }

    #[test]
    fn flag_wins_over_environment() {
        let args = vec!["--lang".to_string(), "de".to_string()];
        assert_eq!(Lang::from_env_or_args(&args), Lang::De);
        let args = vec!["--lang=cs".to_string()];
        assert_eq!(Lang::from_env_or_args(&args), Lang::Cs);
    }

    #[test]
    fn defaults_to_english_regardless_of_the_host_locale() {
        // SAFETY: single-threaded test, no other thread reads the environment.
        unsafe { std::env::set_var("LANG", "cs_CZ.UTF-8") };
        let args: Vec<String> = vec![];
        assert_eq!(Lang::from_env_or_args(&args), Lang::En);
        unsafe { std::env::remove_var("LANG") };
    }
}
