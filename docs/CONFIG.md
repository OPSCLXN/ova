# Configuration d'Ova (client)

Le client lit un fichier **TOML**. Tous les champs sont optionnels : un champ
absent prend sa valeur par défaut. Le client **valide** le fichier au démarrage
et refuse de démarrer avec un message clair si une valeur est invalide (adresse,
nom de thème, accord de touche…).

## Exemple complet

```toml
# Thème : "dark" (défaut), "light" ou "high-contrast".
theme = "dark"

[server]
# Adresse du serveur, "hôte:port".
address = "82.66.160.4:25565"
# Nom TLS présenté (SNI). L'empreinte épinglée ci-dessous fait foi.
server_name = "localhost"
# Empreinte du certificat serveur (DER, hex). Renseignée au premier contact
# (TOFU) ou par provisionnement. Absente = pas encore épinglé.
cert_pin_hex = "aabbccdd…"

# Réaffectations de touches : action = accord. Les actions non listées gardent
# leur touche par défaut.
[keys]
quit = "ctrl+x"
send = "alt+enter"
```

## Thèmes

`dark` (défaut), `light`, `high-contrast`. La palette vit dans `ova-ui`.

## Touches

Un **accord** est une suite de modificateurs puis une touche, séparés par `+` :

- Modificateurs : `ctrl`, `alt` (alias `meta`/`option`), `shift`.
- Touches nommées : `enter`, `esc`, `tab`, `backspace`, `up`, `down`, `left`,
  `right`, `space`, ou un caractère unique (`q`, `?`). Une majuscule (`A`)
  équivaut à `shift` + la minuscule.

Exemples : `ctrl+c`, `alt+enter`, `q`, `up`.

### Actions et touches par défaut

| Action | Par défaut | Rôle |
|---|---|---|
| `quit` | `ctrl+q` | Quitter |
| `help` | `?` | Aide |
| `focus-input` | `i` | Aller au champ de saisie |
| `send` | `enter` | Envoyer le message |
| `next-channel` | `j` | Salon suivant |
| `prev-channel` | `k` | Salon précédent |
| `next-server` | `ctrl+j` | Serveur suivant |
| `prev-server` | `ctrl+k` | Serveur précédent |
| `scroll-up` | `up` | Défiler vers le haut |
| `scroll-down` | `down` | Défiler vers le bas |
| `toggle-mute` | `m` | Couper/activer le micro |
| `toggle-camera` | `c` | Partager/arrêter la caméra |
| `toggle-screen` | `s` | Partager/arrêter l'écran |

Réaffecter une action **déplace** sa touche : l'ancienne touche cesse de
déclencher cette action.

## Validation

Au chargement, le client vérifie : l'adresse est une `SocketAddr` valide ;
`server_name` n'est pas vide ; `cert_pin_hex` est de l'hexadécimal valide (si
présent) ; `theme` est un thème connu ; chaque override de touche nomme une
action connue et un accord analysable. Sinon, démarrage refusé avec la cause.
