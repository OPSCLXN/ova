//! What can be filmed of a desktop, for the systems that let programs choose.

/// Part of a desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// All monitors together.
    All,
    /// One of them, by the name the system gives it.
    Monitor(String),
    /// The contents of a window, even behind others.
    Window(u64),
}

impl Place {
    /// Its id, for whoever chooses.
    pub fn id(&self) -> String {
        match self {
            Place::All => "tout".into(),
            Place::Monitor(name) => format!("moniteur:{name}"),
            Place::Window(id) => format!("fenetre:{id}"),
        }
    }

    /// The other way round; nothing in particular means everything.
    pub fn parse(id: &str) -> Option<Self> {
        if id.is_empty() || id == "tout" {
            return Some(Place::All);
        }
        match id.split_once(':')? {
            ("moniteur", name) => Some(Place::Monitor(name.into())),
            ("fenetre", id) => id.parse().ok().map(Place::Window),
            _ => None,
        }
    }

    /// What to say once it cannot be seen any more.
    pub fn gone(&self) -> &'static str {
        match self {
            Place::Window(_) => "cette fenêtre a été fermée",
            _ => "cet écran n'est plus là",
        }
    }
}

/// A title on one line, whatever a program put in it. `None` if nothing can be read.
pub fn title(text: &str) -> Option<String> {
    let text: String = text.chars().filter(|c| !c.is_control()).collect();
    let text = text.trim();
    (!text.is_empty()).then(|| text.chars().take(120).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_have_a_name_of_their_own() {
        for place in [
            Place::All,
            Place::Monitor("HDMI-1".into()),
            Place::Monitor(r"\\.\DISPLAY1".into()),
            Place::Window(0x0140_0003),
        ] {
            assert_eq!(Place::parse(&place.id()), Some(place));
        }
        assert_eq!(Place::parse(""), Some(Place::All));
        assert_eq!(Place::parse("autre"), None);
        assert_eq!(Place::parse("fenetre:x"), None);
    }

    #[test]
    fn titles_are_fit_to_be_shown() {
        assert_eq!(title(" a\u{1b}[2Jb\n").as_deref(), Some("a[2Jb"));
        assert_eq!(title("\n \t"), None);
        assert_eq!(title(&"é".repeat(500)).unwrap().chars().count(), 120);
    }
}
