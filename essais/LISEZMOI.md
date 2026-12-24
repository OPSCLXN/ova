# Essais réels, sans les vrais appareils

`cargo test` n'ouvre ni micro, ni haut-parleur, ni caméra, ni écran. Les essais d'ici le
font, dans des conteneurs Docker sans réseau, avec de faux appareils : rien de ce que vous
dites ou montrez n'y passe.

    essais/essais.sh images     # construire les images : une fois, demande le réseau
    essais/essais.sh son        # PipeWire et un faux haut-parleur
    essais/essais.sh x11        # un écran X11 en mémoire (TAILLE=3840x2160 pour la 4K)
    essais/essais.sh wayland    # sway et son portail
    essais/essais.sh gnome      # GNOME ; « gnome fenetre » et « gnome refus »
    essais/essais.sh camera     # la caméra d'essai du noyau, dans une machine virtuelle
    essais/essais.sh tout

Ce qui est filmé et les journaux restent dans `target/essais`.

- **Caméra** : la machine virtuelle démarre le noyau de l'ordinateur, sans rien y changer.
  Il doit être lisible (`/boot/vmlinuz-…`) et avoir le module `vivid`, ce qui est le cas de
  Debian, d'Ubuntu et de Fedora. Sans `/dev/kvm`, comptez une à deux minutes.
- **Wayland** : le portail de sway est reconstruit sans une exigence qui n'a de sens
  qu'avec une carte graphique (`images/wayland/sans-carte.py`).
- **Ce que ces essais ne disent pas** : si votre micro et votre caméra marchent. Pour le
  micro, `Ctrl+K`, « réglages du son », puis « Essayer le micro » : on s'entend comme les
  autres nous entendront. Pour la caméra, `F6` dans un appel : on se voit avant de décider
  de se montrer.

Pour retirer les images :

    docker rmi ova-essai-{wayland,gnome,pipewire,x11,camera}

## Ce que `cargo test` parcourt

    rustup component add llvm-tools
    essais/couverture.sh                                # par crate, et les moins parcourus
    essais/couverture.sh crates/ova-net/src/update.rs   # les lignes que rien n'a exécutées

Quelques minutes, et rien d'ouvert non plus. Ce qui parle aux vrais appareils y paraît donc
peu essayé : ce sont les essais du dessus qui s'en chargent.
