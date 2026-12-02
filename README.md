# GTA V Fan Launcher (Rust + CEF)

Launcher fan-made en **Rust** avec **CEF** (Chromium Embedded Framework). Pas d'Electron.
Il ouvre une page HTML locale (ton jeu) dans une fenêtre CEF via un petit serveur 127.0.0.1.

Ce dépôt ne contient **que le code du launcher**, aucune donnée de jeu.

## Structure

```
gta5-launcher/
├── Cargo.toml
├── src/main.rs                    # CEF + serveur local + config
├── ui/index.html                  # menu du launcher (embarqué dans l'exe)
├── launcher.json                  # config locale (ignorée par git)
├── .github/workflows/build.yml    # compilation GitHub Actions (Windows)
└── .gitignore
```

## Config (`launcher.json`, à côté de l'exe)

```json
{ "game_dir": "C:\\chemin\\vers\\le\\jeu", "entry": "game.html", "port": 47831 }
```

- `game_dir` : dossier contenant la page du jeu (relatif à l'exe ou absolu)
- `entry` : page d'entrée
- `port` : port local fixe (garde les sauvegardes du navigateur entre deux lancements)

## Compiler sur GitHub

1. Crée un dépôt, puis `git init`, `git add .`, `git commit`, `git push`.
2. L'onglet **Actions** compile automatiquement (ou *Run workflow*).
3. Récupère `gta5-launcher-windows.zip` dans les **Artifacts**.
4. Release : `git tag v0.1.0 && git push --tags`.

Le zip contient l'exe, les fichiers CEF et un `launcher.json` par défaut ; règle ensuite `game_dir` en local.

## Notes

- La crate `cef` et `export-cef-dir` doivent avoir la même version (141). Si l'API a changé, ajuste `src/main.rs` d'après https://github.com/tauri-apps/cef-rs.
- Non compilé dans l'environnement de création : le premier run GitHub peut demander un petit ajustement.
