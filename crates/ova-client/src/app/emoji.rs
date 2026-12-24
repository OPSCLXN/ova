//! A few hundred emojis, found by name.

/// An emoji and the words it goes by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Emoji {
    /// The emoji.
    pub sign: &'static str,
    /// Its names, separated by spaces, the usual one first.
    names: &'static str,
}

impl Emoji {
    /// Its usual name.
    #[must_use]
    pub fn name(&self) -> &'static str {
        self.names.split(' ').next().unwrap_or_default()
    }

    /// All its names.
    #[must_use]
    pub fn names(&self) -> &'static str {
        self.names
    }
}

macro_rules! emojis {
    ($($sign:literal $names:literal)*) => {
        /// Every emoji known, by theme.
        pub const ALL: &[Emoji] = &[$(Emoji { sign: $sign, names: $names }),*];
    };
}

/// Emojis one of whose names contains `text`. First those whose usual name
/// begins with it, then those with another name that does.
pub fn find(text: &str) -> impl Iterator<Item = &'static Emoji> {
    let text = plain(text);
    let mut found: Vec<(usize, &Emoji)> = ALL
        .iter()
        .filter_map(|e| {
            let mut names = e.names.split(' ').map(plain);
            let usual = names.next().filter(|n| n.starts_with(&text));
            let rank = match usual {
                Some(n) if n == text => 0,
                Some(_) => 1,
                None if names.any(|n| n.starts_with(&text)) => 2,
                None if plain(e.names).contains(&text) => 3,
                None => return None,
            };
            Some((rank, e))
        })
        .collect();
    found.sort_by_key(|(rank, _)| *rank);
    found.into_iter().map(|(_, e)| e)
}

/// Without capitals nor accents.
fn plain(text: &str) -> String {
    text.chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'à' | 'â' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'î' | 'ï' => 'i',
            'ô' => 'o',
            'ù' | 'û' => 'u',
            'ç' => 'c',
            c => c,
        })
        .collect()
}

emojis! {
    "😀" "sourire content smile" "😃" "joie happy" "😄" "rire laugh" "😁" "dents grin"
    "😆" "hilare xd" "😅" "ouf sueur sweat" "😂" "mdr lol larmes joy" "🤣" "ptdr rofl"
    "🙂" "leger_sourire" "🙃" "renverse upside" "😉" "clin_oeil wink" "😊" "rougir blush"
    "😇" "ange innocent" "🥰" "amoureux coeurs" "😍" "yeux_coeur love" "🤩" "etoiles wow"
    "😘" "bisou kiss" "😋" "miam yum" "😛" "langue tongue" "😜" "coquin" "🤪" "fou zany"
    "🤑" "riche argent" "🤗" "calin hug" "🤭" "oups_main" "🤫" "chut shh" "🤔" "hmm pense think"
    "🤐" "bouche_cousue" "🤨" "sourcil doute" "😐" "neutre" "😑" "blase" "😶" "muet"
    "😏" "narquois smirk" "😒" "ennuye unamused" "🙄" "yeux_ciel eyeroll" "😬" "grimace"
    "😌" "soulage relieved" "😔" "pensif triste" "😪" "sommeil sleepy" "😴" "dort zzz sleep"
    "😷" "masque malade" "🤒" "fievre" "🤕" "blesse" "🤢" "nausee" "🤮" "vomir" "🤧" "rhume"
    "🥵" "chaud hot" "🥶" "froid cold" "🥴" "ivre" "😵" "etourdi" "🤯" "explose mind_blown"
    "🤠" "cowboy" "🥳" "fete party" "😎" "cool lunettes" "🤓" "nerd geek" "🧐" "monocle"
    "😕" "confus" "😟" "inquiet worried" "😮" "surpris oh" "😲" "stupefait" "😳" "gene flushed"
    "🥺" "supplie please" "😨" "peur" "😰" "angoisse" "😢" "pleure cry" "😭" "sanglots sob"
    "😱" "effroi scream" "😖" "crispe" "😞" "decu" "😓" "fatigue" "😩" "epuise weary"
    "🥱" "baille yawn" "😤" "souffle triomphe" "😡" "colere rage" "😠" "fache angry"
    "🤬" "jure" "😈" "diablotin devil" "💀" "crane mort skull" "💩" "caca poop" "🤡" "clown"
    "👻" "fantome ghost" "👽" "alien" "🤖" "robot" "😺" "chat_content" "🙈" "singe_yeux"
    "🙉" "singe_oreilles" "🙊" "singe_bouche"
    "👋" "salut coucou wave" "🖐️" "main" "✋" "stop_main" "👌" "ok parfait" "🤏" "petit_peu"
    "✌️" "victoire paix" "🤞" "croise_doigts" "🤟" "je_taime" "🤘" "rock" "🤙" "appelle"
    "👈" "gauche_doigt" "👉" "droite_doigt" "👆" "haut_doigt" "👇" "bas_doigt" "👍" "pouce oui +1 like"
    "👎" "pouce_bas non -1 dislike" "✊" "poing" "👊" "coup_poing" "👏" "bravo applaudir clap"
    "🙌" "hourra mains_levees" "👐" "mains_ouvertes" "🤝" "accord poignee_main" "🙏" "merci prie pray"
    "✍️" "ecrit" "💪" "muscle fort" "🧠" "cerveau" "👀" "yeux regarde eyes" "👁️" "oeil"
    "👶" "bebe" "🧑" "personne" "👪" "famille" "🧑‍💻" "dev informaticien" "🧑‍🍳" "cuisinier" "🤷" "sais_pas shrug"
    "🤦" "facepalm" "🙋" "main_levee" "🏃" "court run" "💃" "danse" "🕺" "danseur"
    "❤️" "coeur heart" "🧡" "coeur_orange" "💛" "coeur_jaune" "💚" "coeur_vert" "💙" "coeur_bleu"
    "💜" "coeur_violet" "🖤" "coeur_noir" "🤍" "coeur_blanc" "💔" "coeur_brise" "💕" "coeurs"
    "💯" "cent 100" "💢" "enerve" "💥" "boum" "💫" "vertige" "💦" "gouttes" "💨" "vent vite"
    "💬" "bulle message" "💭" "pensee" "💤" "zzz_bulle"
    "🐶" "chien dog" "🐱" "chat cat" "🐭" "souris" "🐹" "hamster" "🐰" "lapin" "🦊" "renard fox"
    "🐻" "ours" "🐼" "panda" "🐨" "koala" "🐯" "tigre" "🦁" "lion" "🐮" "vache" "🐷" "cochon"
    "🐸" "grenouille" "🐵" "singe" "🐔" "poule" "🐧" "pingouin linux" "🐦" "oiseau" "🦆" "canard"
    "🦉" "hibou" "🐺" "loup" "🐴" "cheval" "🦄" "licorne" "🐝" "abeille" "🐛" "chenille bug"
    "🦋" "papillon" "🐌" "escargot" "🐢" "tortue" "🐍" "serpent python" "🦀" "crabe rust"
    "🐙" "poulpe" "🐬" "dauphin" "🐳" "baleine docker" "🦈" "requin" "🐊" "crocodile"
    "🌸" "fleur" "🌹" "rose" "🌻" "tournesol" "🌱" "pousse" "🌲" "sapin" "🌳" "arbre" "🌵" "cactus"
    "🍀" "trefle chance" "🍂" "automne feuilles" "🍄" "champignon" "🌍" "terre monde" "🌙" "lune"
    "☀️" "soleil sun" "⛅" "nuages_soleil" "☁️" "nuage" "🌧️" "pluie" "⛈️" "orage" "❄️" "neige flocon"
    "⚡" "eclair rapide" "🔥" "feu fire" "🌈" "arc_en_ciel" "⭐" "etoile star" "✨" "brillant sparkles"
    "🌊" "vague"
    "🍏" "pomme_verte" "🍎" "pomme" "🍌" "banane" "🍉" "pasteque" "🍇" "raisin" "🍓" "fraise"
    "🍒" "cerise" "🍑" "peche" "🍍" "ananas" "🥑" "avocat" "🥕" "carotte" "🌽" "mais" "🌶️" "piment"
    "🥖" "baguette" "🥐" "croissant" "🍞" "pain" "🧀" "fromage" "🥚" "oeuf" "🥓" "bacon"
    "🍔" "burger" "🍟" "frites" "🍕" "pizza" "🌮" "taco" "🍜" "nouilles" "🍣" "sushi" "🍦" "glace"
    "🍩" "beignet" "🍪" "cookie" "🎂" "gateau anniversaire" "🍫" "chocolat" "🍿" "popcorn"
    "☕" "cafe coffee" "🍵" "the" "🍺" "biere" "🍻" "sante trinquer" "🥂" "champagne" "🍷" "vin"
    "🍴" "couverts manger"
    "⚽" "foot" "🏀" "basket" "🎾" "tennis" "🏆" "trophee" "🥇" "or premier" "🥈" "argent_medaille"
    "🥉" "bronze" "🎮" "jeu manette game" "🎲" "de hasard" "🎯" "cible" "🎨" "art palette"
    "🎬" "film clap_cinema" "🎤" "micro" "🎧" "casque musique" "🎵" "note" "🎸" "guitare" "🎹" "piano"
    "🎉" "tada confettis" "🎊" "confetti" "🎁" "cadeau" "🎈" "ballon" "🎄" "noel sapin_noel" "🎅" "pere_noel"
    "🎃" "citrouille halloween"
    "🚗" "voiture" "🚌" "bus" "🚲" "velo" "🚄" "train" "✈️" "avion" "🚀" "fusee rocket" "🚢" "bateau"
    "🏠" "maison" "🏢" "bureau" "🏖️" "plage vacances" "⛰️" "montagne" "🗺️" "carte"
    "⌚" "montre" "📱" "telephone mobile" "💻" "ordinateur pc" "🖥️" "ecran" "⌨️" "clavier" "🖱️" "souris_pc"
    "💾" "disquette sauvegarde" "📷" "photo appareil" "🎥" "camera" "📺" "tele" "🔋" "batterie"
    "💡" "idee ampoule" "🔦" "lampe" "📚" "livres" "📖" "lire" "💰" "sous_argent" "💸" "depense"
    "✉️" "lettre mail" "📦" "colis paquet" "📝" "memo note_ecrite" "📅" "date agenda" "📌" "epingle"
    "📎" "trombone" "✂️" "ciseaux" "🔒" "verrou" "🔓" "ouvert" "🔑" "cle" "🔨" "marteau" "🔧" "outil"
    "⚙️" "reglages engrenage" "🧪" "test essai" "🔬" "microscope" "💊" "pilule" "🧹" "balai" "🛒" "courses"
    "⏰" "reveil" "⏳" "sablier attends" "🔔" "cloche" "🔕" "silence" "🔊" "son" "🔇" "muet_son"
    "✅" "fait valide check" "☑️" "coche" "❌" "croix faux" "❓" "question" "❗" "attention_point" "⚠️" "attention warning"
    "🚫" "interdit" "⛔" "sens_interdit" "♻️" "recycler" "➡️" "fleche_droite" "⬅️" "fleche_gauche"
    "⬆️" "fleche_haut" "⬇️" "fleche_bas" "🔄" "recommence" "➕" "plus" "➖" "moins" "🔴" "rouge"
    "🟢" "vert" "🟡" "jaune" "🔵" "bleu" "⚫" "noir" "⚪" "blanc" "🏁" "arrivee" "🏳️‍🌈" "pride" "🇫🇷" "france"
    "🇪🇺" "europe"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn found_by_the_beginning_first() {
        assert_eq!(find("coeur").next().unwrap().sign, "❤️");
        assert_eq!(find("coeu").next().unwrap().sign, "❤️");
        assert_eq!(find("Fusée").next().unwrap().sign, "🚀");
        assert!(find("chat").count() >= 2);
        assert_eq!(find("azertyuiop").count(), 0);
    }

    #[test]
    fn signs_are_unique_and_take_two_cells_or_one() {
        let mut seen = std::collections::HashSet::new();
        for e in ALL {
            assert!(seen.insert(e.sign), "{} twice", e.sign);
            assert!(!e.name().is_empty());
            assert!(
                (1..=2).contains(&ova_term::text::width(e.sign)),
                "{}",
                e.sign
            );
        }
        assert!(ALL.len() > 300, "{}", ALL.len());
    }
}
