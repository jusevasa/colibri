//! Subórdenes y opciones descritas para las sugerencias con Tab (como las de Warp), escritas
//! a mano para las órdenes que más se usan. Cada texto va en español y en inglés: el idioma
//! de la interfaz elige (`desc`).

/// Una suborden con su descripción y sus opciones.
pub struct Sub {
    pub name: &'static str,
    pub desc: (&'static str, &'static str),
    pub options: &'static [Opt],
}

/// Una opción: sus nombres (corto y largo, si los tiene) y qué hace.
pub struct Opt {
    pub names: &'static [&'static str],
    pub desc: (&'static str, &'static str),
}

/// El texto en el idioma de la interfaz.
pub fn desc(d: (&'static str, &'static str)) -> &'static str {
    match crate::i18n::lang() {
        crate::i18n::Lang::Es => d.0,
        crate::i18n::Lang::En => d.1,
    }
}

/// Las subórdenes descritas de una orden (`podman` comparte las de `docker`).
pub fn table(command: &str) -> Option<&'static [Sub]> {
    Some(match command {
        "git" => GIT,
        "brew" => BREW,
        "pnpm" => PNPM,
        "yarn" => YARN,
        "docker" | "podman" => DOCKER,
        _ => return None,
    })
}

/// Una suborden de una orden por su nombre.
pub fn sub(command: &str, name: &str) -> Option<&'static Sub> {
    table(command)?.iter().find(|s| s.name == name)
}

/// Opciones generales (antes de la suborden) que llevan un valor detrás: ese valor no es
/// la suborden (`git -C carpeta status`, `docker --context x ps`).
pub fn takes_value(command: &str, option: &str) -> bool {
    match command {
        "git" => matches!(option, "-C" | "-c"),
        "docker" | "podman" => matches!(
            option,
            "-c" | "--context" | "-H" | "--host" | "--config" | "-l" | "--log-level"
        ),
        "pnpm" => matches!(option, "-C" | "--dir" | "--filter" | "-F"),
        "yarn" => matches!(option, "--cwd"),
        _ => false,
    }
}

/// Atajo para la tabla de una suborden sin opciones descritas.
const fn s(name: &'static str, es: &'static str, en: &'static str) -> Sub {
    Sub {
        name,
        desc: (es, en),
        options: &[],
    }
}

const fn o(names: &'static [&'static str], es: &'static str, en: &'static str) -> Opt {
    Opt {
        names,
        desc: (es, en),
    }
}

/// Subórdenes de git, de la más usada a la menos.
pub static GIT: &[Sub] = &[
    Sub {
        name: "status",
        desc: (
            "Muestra el estado del árbol de trabajo",
            "Show the working tree status",
        ),
        options: &[
            o(
                &["-s", "--short"],
                "Formato corto",
                "Give the output in the short format",
            ),
            o(
                &["-b", "--branch"],
                "Muestra la rama y su seguimiento",
                "Show branch and tracking info",
            ),
            o(
                &["-u", "--untracked-files"],
                "Muestra los archivos sin seguimiento",
                "Show untracked files",
            ),
        ],
    },
    Sub {
        name: "add",
        desc: (
            "Añade cambios al área de preparación",
            "Add file contents to the index",
        ),
        options: &[
            o(
                &["-A", "--all"],
                "Añade todos los cambios, también los borrados",
                "Add all changes, including removals",
            ),
            o(
                &["-p", "--patch"],
                "Elige los trozos uno a uno",
                "Interactively choose hunks to add",
            ),
            o(
                &["-u", "--update"],
                "Solo archivos ya seguidos",
                "Only update tracked files",
            ),
            o(
                &["-n", "--dry-run"],
                "Muestra qué haría sin hacerlo",
                "Show what would be added",
            ),
            o(
                &["-f", "--force"],
                "Añade también archivos ignorados",
                "Allow adding ignored files",
            ),
        ],
    },
    Sub {
        name: "commit",
        desc: (
            "Guarda los cambios preparados en el repositorio",
            "Record changes to the repository",
        ),
        options: &[
            o(
                &["-m", "--message"],
                "Usa este mensaje",
                "Use the given message",
            ),
            o(
                &["-a", "--all"],
                "Prepara antes los archivos modificados",
                "Stage modified and deleted files first",
            ),
            o(
                &["--amend"],
                "Rehace el último commit",
                "Amend the previous commit",
            ),
            o(
                &["--no-edit"],
                "Conserva el mensaje sin abrir el editor",
                "Reuse the message without editing",
            ),
            o(
                &["--fixup"],
                "Commit de corrección para un commit dado",
                "Create a fixup commit for a commit",
            ),
            o(
                &["-S", "--gpg-sign"],
                "Firma el commit",
                "GPG-sign the commit",
            ),
            o(
                &["--allow-empty"],
                "Permite un commit sin cambios",
                "Allow a commit with no changes",
            ),
            o(
                &["-n", "--no-verify"],
                "Se salta los ganchos",
                "Bypass pre-commit and commit-msg hooks",
            ),
        ],
    },
    Sub {
        name: "push",
        desc: (
            "Sube los commits a un remoto",
            "Update remote refs with local commits",
        ),
        options: &[
            o(
                &["-u", "--set-upstream"],
                "Fija el remoto como rama de seguimiento",
                "Set upstream for the branch",
            ),
            o(
                &["-f", "--force"],
                "Fuerza la subida (reescribe el remoto)",
                "Force the update",
            ),
            o(
                &["--force-with-lease"],
                "Fuerza solo si el remoto no cambió",
                "Force only if the remote is as expected",
            ),
            o(&["--tags"], "Sube también las etiquetas", "Push all tags"),
            o(
                &["-d", "--delete"],
                "Borra la rama remota",
                "Delete the remote ref",
            ),
            o(
                &["-n", "--dry-run"],
                "Muestra qué haría sin hacerlo",
                "Do everything except send the updates",
            ),
        ],
    },
    Sub {
        name: "pull",
        desc: (
            "Trae cambios de un remoto y los integra",
            "Fetch from a remote and integrate",
        ),
        options: &[
            o(
                &["-r", "--rebase"],
                "Integra con rebase en vez de merge",
                "Rebase instead of merging",
            ),
            o(
                &["--ff-only"],
                "Solo si puede avanzar sin merge",
                "Only fast-forward",
            ),
            o(
                &["--no-rebase"],
                "Integra con merge",
                "Merge instead of rebasing",
            ),
            o(
                &["--autostash"],
                "Guarda y recupera cambios sin commit",
                "Stash and reapply local changes",
            ),
        ],
    },
    Sub {
        name: "checkout",
        desc: (
            "Cambia de rama o restaura archivos",
            "Switch branches or restore files",
        ),
        options: &[
            o(
                &["-b"],
                "Crea una rama nueva y cambia a ella",
                "Create a new branch and switch to it",
            ),
            o(
                &["-B"],
                "Crea o reinicia la rama y cambia a ella",
                "Create or reset a branch and switch to it",
            ),
            o(
                &["-t", "--track"],
                "Sigue la rama remota",
                "Set up tracking",
            ),
            o(
                &["-f", "--force"],
                "Descarta los cambios locales",
                "Throw away local changes",
            ),
            o(
                &["--orphan"],
                "Crea una rama sin historia",
                "Create a branch with no history",
            ),
            o(
                &["-p", "--patch"],
                "Elige los trozos uno a uno",
                "Interactively select hunks",
            ),
        ],
    },
    Sub {
        name: "switch",
        desc: ("Cambia de rama", "Switch branches"),
        options: &[
            o(
                &["-c", "--create"],
                "Crea una rama nueva y cambia a ella",
                "Create a new branch and switch to it",
            ),
            o(
                &["-C", "--force-create"],
                "Crea o reinicia la rama",
                "Create or reset a branch",
            ),
            o(
                &["-d", "--detach"],
                "Cambia a un commit sin rama",
                "Detach HEAD at a commit",
            ),
            o(
                &["-t", "--track"],
                "Sigue la rama remota",
                "Set up tracking",
            ),
            o(
                &["--discard-changes"],
                "Descarta los cambios locales",
                "Throw away local changes",
            ),
        ],
    },
    Sub {
        name: "branch",
        desc: (
            "Lista, crea o borra ramas",
            "List, create, or delete branches",
        ),
        options: &[
            o(
                &["-a", "--all"],
                "Lista también las remotas",
                "List local and remote branches",
            ),
            o(
                &["-r", "--remotes"],
                "Lista solo las remotas",
                "List remote branches",
            ),
            o(
                &["-d", "--delete"],
                "Borra una rama ya integrada",
                "Delete a merged branch",
            ),
            o(
                &["-D"],
                "Borra una rama aunque no esté integrada",
                "Force-delete a branch",
            ),
            o(&["-m", "--move"], "Renombra una rama", "Rename a branch"),
            o(
                &["-M"],
                "Renombra aunque exista el nombre",
                "Force-rename a branch",
            ),
            o(
                &["-v", "--verbose"],
                "Muestra el último commit de cada una",
                "Show the last commit of each",
            ),
            o(
                &["-u", "--set-upstream-to"],
                "Fija la rama de seguimiento",
                "Set the upstream branch",
            ),
            o(
                &["--merged"],
                "Solo las ya integradas",
                "Only merged branches",
            ),
            o(
                &["--no-merged"],
                "Solo las no integradas",
                "Only unmerged branches",
            ),
        ],
    },
    Sub {
        name: "log",
        desc: ("Muestra la historia de commits", "Show commit logs"),
        options: &[
            o(&["--oneline"], "Un commit por línea", "One commit per line"),
            o(
                &["--graph"],
                "Dibuja el grafo de ramas",
                "Draw the branch graph",
            ),
            o(&["--all"], "Todas las ramas", "Show all refs"),
            o(
                &["-p", "--patch"],
                "Muestra los cambios de cada commit",
                "Show the patch of each commit",
            ),
            o(
                &["--stat"],
                "Resumen de archivos cambiados",
                "Show a diffstat",
            ),
            o(
                &["-n", "--max-count"],
                "Limita el número de commits",
                "Limit the number of commits",
            ),
            o(&["--author"], "Solo los de un autor", "Limit to an author"),
            o(
                &["--since"],
                "Desde una fecha",
                "Show commits more recent than a date",
            ),
        ],
    },
    Sub {
        name: "diff",
        desc: ("Muestra los cambios", "Show changes"),
        options: &[
            o(
                &["--staged", "--cached"],
                "Lo preparado frente al último commit",
                "Staged changes against HEAD",
            ),
            o(
                &["--stat"],
                "Resumen de archivos cambiados",
                "Show a diffstat",
            ),
            o(
                &["--name-only"],
                "Solo los nombres de archivo",
                "Show only file names",
            ),
            o(
                &["--word-diff"],
                "Diferencias por palabra",
                "Show a word diff",
            ),
        ],
    },
    Sub {
        name: "fetch",
        desc: (
            "Descarga objetos y referencias de un remoto",
            "Download objects and refs from a remote",
        ),
        options: &[
            o(&["--all"], "De todos los remotos", "Fetch all remotes"),
            o(
                &["-p", "--prune"],
                "Quita las ramas remotas que ya no existen",
                "Prune deleted remote branches",
            ),
            o(&["--tags"], "Trae también las etiquetas", "Fetch all tags"),
        ],
    },
    Sub {
        name: "merge",
        desc: (
            "Une la historia de otra rama",
            "Join development histories together",
        ),
        options: &[
            o(
                &["--no-ff"],
                "Crea siempre un commit de merge",
                "Always create a merge commit",
            ),
            o(
                &["--ff-only"],
                "Solo si puede avanzar sin merge",
                "Only fast-forward",
            ),
            o(
                &["--squash"],
                "Junta los cambios sin hacer commit",
                "Squash changes without committing",
            ),
            o(
                &["--abort"],
                "Cancela el merge en curso",
                "Abort the current merge",
            ),
            o(
                &["--continue"],
                "Sigue tras resolver conflictos",
                "Continue after resolving conflicts",
            ),
        ],
    },
    Sub {
        name: "rebase",
        desc: (
            "Reaplica commits sobre otra base",
            "Reapply commits on top of another base",
        ),
        options: &[
            o(
                &["-i", "--interactive"],
                "Edita la lista de commits",
                "Edit the list of commits",
            ),
            o(
                &["--continue"],
                "Sigue tras resolver conflictos",
                "Continue after resolving conflicts",
            ),
            o(
                &["--abort"],
                "Cancela el rebase en curso",
                "Abort the current rebase",
            ),
            o(
                &["--skip"],
                "Se salta el commit actual",
                "Skip the current commit",
            ),
            o(
                &["--onto"],
                "Usa otra base nueva",
                "Rebase onto a given base",
            ),
            o(
                &["--autosquash"],
                "Ordena los fixup automáticamente",
                "Move fixup commits automatically",
            ),
        ],
    },
    Sub {
        name: "stash",
        desc: (
            "Guarda los cambios sin commit para más tarde",
            "Stash away local changes",
        ),
        options: &[
            o(
                &["-u", "--include-untracked"],
                "Incluye archivos sin seguimiento",
                "Include untracked files",
            ),
            o(&["-m", "--message"], "Ponle un mensaje", "Add a message"),
            o(
                &["-p", "--patch"],
                "Elige los trozos uno a uno",
                "Interactively select hunks",
            ),
        ],
    },
    Sub {
        name: "reset",
        desc: (
            "Mueve la rama actual a otro commit",
            "Reset current HEAD to a state",
        ),
        options: &[
            o(
                &["--soft"],
                "Conserva los cambios preparados",
                "Keep changes staged",
            ),
            o(
                &["--mixed"],
                "Conserva los cambios sin preparar",
                "Keep changes unstaged",
            ),
            o(
                &["--hard"],
                "Descarta todos los cambios",
                "Discard all changes",
            ),
        ],
    },
    Sub {
        name: "restore",
        desc: (
            "Restaura archivos del árbol de trabajo",
            "Restore working tree files",
        ),
        options: &[
            o(
                &["-S", "--staged"],
                "Quita los cambios del área de preparación",
                "Restore the index",
            ),
            o(
                &["-s", "--source"],
                "Restaura desde otro commit",
                "Restore from a given tree",
            ),
            o(
                &["-p", "--patch"],
                "Elige los trozos uno a uno",
                "Interactively select hunks",
            ),
        ],
    },
    Sub {
        name: "clone",
        desc: (
            "Clona un repositorio en una carpeta nueva",
            "Clone a repository into a new directory",
        ),
        options: &[
            o(
                &["--depth"],
                "Solo los últimos commits",
                "Create a shallow clone",
            ),
            o(
                &["-b", "--branch"],
                "Clona esta rama",
                "Check out this branch",
            ),
            o(
                &["--recurse-submodules"],
                "Clona también los submódulos",
                "Clone submodules too",
            ),
        ],
    },
    Sub {
        name: "show",
        desc: (
            "Muestra un commit u otro objeto",
            "Show various types of objects",
        ),
        options: &[
            o(
                &["--stat"],
                "Resumen de archivos cambiados",
                "Show a diffstat",
            ),
            o(
                &["--name-only"],
                "Solo los nombres de archivo",
                "Show only file names",
            ),
        ],
    },
    Sub {
        name: "cherry-pick",
        desc: (
            "Aplica los cambios de commits existentes",
            "Apply the changes of existing commits",
        ),
        options: &[
            o(
                &["--continue"],
                "Sigue tras resolver conflictos",
                "Continue after resolving conflicts",
            ),
            o(
                &["--abort"],
                "Cancela la operación en curso",
                "Abort the current operation",
            ),
            o(
                &["-n", "--no-commit"],
                "Aplica sin hacer commit",
                "Apply without committing",
            ),
        ],
    },
    Sub {
        name: "tag",
        desc: (
            "Crea, lista o borra etiquetas",
            "Create, list, or delete tags",
        ),
        options: &[
            o(
                &["-a", "--annotate"],
                "Etiqueta anotada",
                "Make an annotated tag",
            ),
            o(
                &["-m", "--message"],
                "Mensaje de la etiqueta",
                "Tag message",
            ),
            o(&["-d", "--delete"], "Borra una etiqueta", "Delete a tag"),
            o(&["-l", "--list"], "Lista las etiquetas", "List tags"),
        ],
    },
    Sub {
        name: "remote",
        desc: ("Gestiona los remotos", "Manage remote repositories"),
        options: &[o(
            &["-v", "--verbose"],
            "Muestra las direcciones",
            "Show remote URLs",
        )],
    },
    Sub {
        name: "init",
        desc: ("Crea un repositorio vacío", "Create an empty repository"),
        options: &[o(
            &["-b", "--initial-branch"],
            "Nombre de la primera rama",
            "Name of the initial branch",
        )],
    },
    Sub {
        name: "mv",
        desc: ("Mueve o renombra un archivo", "Move or rename a file"),
        options: &[],
    },
    Sub {
        name: "rm",
        desc: (
            "Quita archivos del repositorio",
            "Remove files from the working tree and index",
        ),
        options: &[
            o(
                &["--cached"],
                "Solo del repositorio, no del disco",
                "Only remove from the index",
            ),
            o(&["-r"], "Carpetas enteras", "Recursive removal"),
        ],
    },
    Sub {
        name: "revert",
        desc: (
            "Deshace un commit con otro nuevo",
            "Revert existing commits",
        ),
        options: &[o(
            &["--no-edit"],
            "Sin abrir el editor",
            "Do not edit the message",
        )],
    },
    Sub {
        name: "blame",
        desc: (
            "Muestra quién cambió cada línea",
            "Show who changed each line",
        ),
        options: &[],
    },
    Sub {
        name: "bisect",
        desc: (
            "Busca por bisección el commit que trajo un fallo",
            "Find the commit that introduced a bug",
        ),
        options: &[],
    },
    Sub {
        name: "worktree",
        desc: (
            "Gestiona varios árboles de trabajo",
            "Manage multiple working trees",
        ),
        options: &[],
    },
    Sub {
        name: "submodule",
        desc: ("Gestiona los submódulos", "Manage submodules"),
        options: &[],
    },
    Sub {
        name: "config",
        desc: ("Lee o cambia la configuración", "Get and set options"),
        options: &[
            o(
                &["--global"],
                "La configuración del usuario",
                "Use the user-wide config",
            ),
            o(
                &["--local"],
                "La configuración del repositorio",
                "Use the repository config",
            ),
            o(&["-l", "--list"], "Lista todo", "List all variables"),
        ],
    },
    Sub {
        name: "reflog",
        desc: (
            "Historia de dónde estuvo cada referencia",
            "Manage reflog information",
        ),
        options: &[],
    },
    Sub {
        name: "clean",
        desc: ("Borra archivos sin seguimiento", "Remove untracked files"),
        options: &[
            o(
                &["-n", "--dry-run"],
                "Muestra qué borraría",
                "Show what would be removed",
            ),
            o(
                &["-f", "--force"],
                "Borra de verdad",
                "Actually remove files",
            ),
            o(&["-d"], "También carpetas", "Remove directories too"),
        ],
    },
];

/// Homebrew.
pub static BREW: &[Sub] = &[
    Sub {
        name: "install",
        desc: ("Instala una fórmula o un cask", "Install a formula or cask"),
        options: &[
            o(&["--cask"], "Instala un cask (app)", "Install a cask"),
            o(&["--formula"], "Instala una fórmula", "Install a formula"),
            o(
                &["-f", "--force"],
                "Instala aunque ya esté",
                "Install even if already installed",
            ),
            o(
                &["--HEAD"],
                "Desde la rama principal del proyecto",
                "Install the HEAD version",
            ),
            o(
                &["-v", "--verbose"],
                "Muestra todo lo que hace",
                "Print the verification and post-install steps",
            ),
        ],
    },
    Sub {
        name: "upgrade",
        desc: (
            "Actualiza lo instalado",
            "Upgrade outdated formulae and casks",
        ),
        options: &[
            o(&["--cask"], "Solo casks", "Only upgrade casks"),
            o(&["--formula"], "Solo fórmulas", "Only upgrade formulae"),
            o(
                &["--greedy"],
                "También casks que se actualizan solos",
                "Also upgrade auto-updating casks",
            ),
            o(
                &["-n", "--dry-run"],
                "Muestra qué haría",
                "Show what would be upgraded",
            ),
        ],
    },
    s(
        "update",
        "Actualiza Homebrew y la lista de fórmulas",
        "Fetch the newest version of Homebrew and all formulae",
    ),
    Sub {
        name: "uninstall",
        desc: (
            "Desinstala una fórmula o un cask",
            "Uninstall a formula or cask",
        ),
        options: &[
            o(&["--cask"], "Un cask", "Treat all arguments as casks"),
            o(
                &["--zap"],
                "Borra también sus archivos de apoyo",
                "Remove all files associated with a cask",
            ),
            o(
                &["-f", "--force"],
                "Borra todas las versiones",
                "Delete all installed versions",
            ),
        ],
    },
    Sub {
        name: "search",
        desc: ("Busca fórmulas y casks", "Search for formulae and casks"),
        options: &[
            o(&["--cask"], "Solo casks", "Only search casks"),
            o(&["--formula"], "Solo fórmulas", "Only search formulae"),
        ],
    },
    Sub {
        name: "list",
        desc: ("Lista lo instalado", "List installed formulae and casks"),
        options: &[
            o(&["--cask"], "Solo casks", "Only list casks"),
            o(&["--formula"], "Solo fórmulas", "Only list formulae"),
            o(
                &["--versions"],
                "Con sus versiones",
                "Show the version numbers",
            ),
        ],
    },
    s(
        "info",
        "Información de una fórmula o un cask",
        "Display information about a formula or cask",
    ),
    Sub {
        name: "outdated",
        desc: (
            "Lista lo que tiene versión nueva",
            "List outdated formulae and casks",
        ),
        options: &[o(
            &["--greedy"],
            "También casks que se actualizan solos",
            "Also include auto-updating casks",
        )],
    },
    Sub {
        name: "cleanup",
        desc: (
            "Borra versiones viejas y descargas",
            "Remove old versions and cached downloads",
        ),
        options: &[
            o(
                &["-n", "--dry-run"],
                "Muestra qué borraría",
                "Show what would be removed",
            ),
            o(
                &["--prune"],
                "Borra descargas más viejas que N días",
                "Remove cache files older than N days",
            ),
        ],
    },
    s(
        "doctor",
        "Busca problemas en la instalación",
        "Check your system for potential problems",
    ),
    s(
        "services",
        "Gestiona servicios en segundo plano",
        "Manage background services",
    ),
    s(
        "tap",
        "Añade un repositorio de fórmulas",
        "Tap a formula repository",
    ),
    s(
        "untap",
        "Quita un repositorio de fórmulas",
        "Remove a tapped repository",
    ),
    s(
        "reinstall",
        "Desinstala e instala de nuevo",
        "Uninstall and then reinstall",
    ),
    s(
        "pin",
        "Fija la versión (no se actualiza)",
        "Pin a formula so it is not upgraded",
    ),
    s("unpin", "Deja que se actualice", "Unpin a formula"),
    s(
        "link",
        "Enlaza los archivos de una fórmula",
        "Symlink a formula's files",
    ),
    s(
        "unlink",
        "Quita los enlaces de una fórmula",
        "Remove a formula's symlinks",
    ),
    s("deps", "Muestra las dependencias", "Show dependencies"),
    s(
        "uses",
        "Qué depende de una fórmula",
        "Show formulae that depend on a formula",
    ),
    s(
        "leaves",
        "Lo instalado de lo que nada depende",
        "List installed formulae that are not dependencies",
    ),
    s(
        "autoremove",
        "Quita dependencias que ya nadie usa",
        "Uninstall unused dependencies",
    ),
    s(
        "bundle",
        "Instala desde un Brewfile",
        "Install from a Brewfile",
    ),
    s(
        "home",
        "Abre la web de una fórmula",
        "Open a formula's homepage",
    ),
    s("edit", "Edita una fórmula", "Edit a formula"),
    s(
        "config",
        "Muestra la configuración de Homebrew",
        "Show Homebrew and system configuration",
    ),
    s(
        "trust",
        "Confía en un tap de terceros",
        "Trust a third-party tap",
    ),
];

/// pnpm.
pub static PNPM: &[Sub] = &[
    Sub {
        name: "install",
        desc: (
            "Instala las dependencias del proyecto",
            "Install all dependencies",
        ),
        options: &[
            o(
                &["--frozen-lockfile"],
                "Falla si el lockfile no está al día",
                "Fail if the lockfile needs updates",
            ),
            o(
                &["-P", "--prod"],
                "Solo las de producción",
                "Only production dependencies",
            ),
            o(
                &["--offline"],
                "Sin red, solo la caché",
                "Use only the store, no network",
            ),
            o(
                &["-r", "--recursive"],
                "En todos los paquetes del workspace",
                "In every workspace package",
            ),
        ],
    },
    Sub {
        name: "add",
        desc: ("Añade una dependencia", "Add a package"),
        options: &[
            o(
                &["-D", "--save-dev"],
                "Como dependencia de desarrollo",
                "Save to devDependencies",
            ),
            o(
                &["-O", "--save-optional"],
                "Como dependencia opcional",
                "Save to optionalDependencies",
            ),
            o(
                &["-E", "--save-exact"],
                "Con la versión exacta",
                "Save the exact version",
            ),
            o(&["-g", "--global"], "Global", "Install globally"),
            o(
                &["-w", "--workspace-root"],
                "En la raíz del workspace",
                "Add to the workspace root",
            ),
        ],
    },
    Sub {
        name: "remove",
        desc: ("Quita una dependencia", "Remove a package"),
        options: &[o(&["-g", "--global"], "Global", "Remove a global package")],
    },
    Sub {
        name: "update",
        desc: ("Actualiza dependencias", "Update packages"),
        options: &[
            o(
                &["-L", "--latest"],
                "A la última versión, ignorando rangos",
                "Update to the latest version",
            ),
            o(
                &["-i", "--interactive"],
                "Elige cuáles",
                "Choose which to update",
            ),
            o(
                &["-r", "--recursive"],
                "En todos los paquetes del workspace",
                "In every workspace package",
            ),
        ],
    },
    Sub {
        name: "run",
        desc: (
            "Ejecuta un script de package.json",
            "Run a package.json script",
        ),
        options: &[
            o(
                &["-r", "--recursive"],
                "En todos los paquetes del workspace",
                "In every workspace package",
            ),
            o(&["--parallel"], "En paralelo", "Run in parallel"),
            o(
                &["--if-present"],
                "Sin error si no existe",
                "No error if the script is missing",
            ),
        ],
    },
    s("dev", "Ejecuta el script dev", "Run the dev script"),
    s("build", "Ejecuta el script build", "Run the build script"),
    s("test", "Ejecuta el script test", "Run the test script"),
    s("start", "Ejecuta el script start", "Run the start script"),
    s(
        "exec",
        "Ejecuta una orden con las dependencias en el PATH",
        "Execute a command with dependencies on PATH",
    ),
    s(
        "dlx",
        "Descarga y ejecuta un paquete sin instalarlo",
        "Fetch and run a package without installing",
    ),
    s(
        "create",
        "Crea un proyecto desde una plantilla",
        "Create a project from a starter kit",
    ),
    s("init", "Crea un package.json", "Create a package.json"),
    s(
        "outdated",
        "Lista dependencias con versión nueva",
        "Check for outdated packages",
    ),
    s(
        "list",
        "Lista las dependencias instaladas",
        "List installed packages",
    ),
    s(
        "why",
        "Por qué está instalado un paquete",
        "Show why a package is installed",
    ),
    s(
        "audit",
        "Busca vulnerabilidades",
        "Check for known vulnerabilities",
    ),
    s(
        "store",
        "Gestiona el almacén de paquetes",
        "Manage the package store",
    ),
    s("publish", "Publica el paquete", "Publish a package"),
    s("link", "Enlaza un paquete local", "Link a local package"),
];

/// Yarn.
pub static YARN: &[Sub] = &[
    s(
        "install",
        "Instala las dependencias del proyecto",
        "Install all dependencies",
    ),
    Sub {
        name: "add",
        desc: ("Añade una dependencia", "Add a package"),
        options: &[
            o(
                &["-D", "--dev"],
                "Como dependencia de desarrollo",
                "Save to devDependencies",
            ),
            o(
                &["-P", "--peer"],
                "Como dependencia peer",
                "Save to peerDependencies",
            ),
            o(
                &["-O", "--optional"],
                "Como dependencia opcional",
                "Save to optionalDependencies",
            ),
            o(
                &["-E", "--exact"],
                "Con la versión exacta",
                "Save the exact version",
            ),
        ],
    },
    s("remove", "Quita una dependencia", "Remove a package"),
    Sub {
        name: "upgrade",
        desc: ("Actualiza dependencias", "Upgrade packages"),
        options: &[o(
            &["-L", "--latest"],
            "A la última versión, ignorando rangos",
            "Upgrade to the latest version",
        )],
    },
    s(
        "up",
        "Actualiza dependencias (Yarn 2+)",
        "Upgrade packages (Yarn 2+)",
    ),
    s(
        "run",
        "Ejecuta un script de package.json",
        "Run a package.json script",
    ),
    s("dev", "Ejecuta el script dev", "Run the dev script"),
    s("build", "Ejecuta el script build", "Run the build script"),
    s("test", "Ejecuta el script test", "Run the test script"),
    s("start", "Ejecuta el script start", "Run the start script"),
    s(
        "dlx",
        "Descarga y ejecuta un paquete sin instalarlo",
        "Run a package without installing it",
    ),
    s(
        "exec",
        "Ejecuta una orden con las dependencias en el PATH",
        "Execute a shell command",
    ),
    s(
        "create",
        "Crea un proyecto desde una plantilla",
        "Create a project from a starter kit",
    ),
    s("init", "Crea un package.json", "Create a package.json"),
    s(
        "why",
        "Por qué está instalado un paquete",
        "Show why a package is installed",
    ),
    s(
        "outdated",
        "Lista dependencias con versión nueva",
        "Check for outdated packages",
    ),
    s(
        "workspace",
        "Ejecuta una orden en un paquete del workspace",
        "Run a command in a workspace",
    ),
    s(
        "workspaces",
        "Órdenes sobre todos los workspaces",
        "Commands for all workspaces",
    ),
    s("cache", "Gestiona la caché", "Manage the cache"),
    s(
        "global",
        "Paquetes globales (Yarn 1)",
        "Global packages (Yarn 1)",
    ),
    s("publish", "Publica el paquete", "Publish a package"),
    s("link", "Enlaza un paquete local", "Link a local package"),
];

/// Docker (y Podman, que acepta las mismas órdenes).
pub static DOCKER: &[Sub] = &[
    Sub {
        name: "ps",
        desc: ("Lista los contenedores", "List containers"),
        options: &[
            o(
                &["-a", "--all"],
                "También los parados",
                "Show all containers",
            ),
            o(&["-q", "--quiet"], "Solo los ids", "Only display IDs"),
            o(
                &["-f", "--filter"],
                "Filtra por una condición",
                "Filter output",
            ),
        ],
    },
    Sub {
        name: "run",
        desc: (
            "Crea y arranca un contenedor",
            "Create and run a new container",
        ),
        options: &[
            o(
                &["-d", "--detach"],
                "En segundo plano",
                "Run in the background",
            ),
            o(
                &["-it"],
                "Interactivo con terminal",
                "Interactive with a TTY",
            ),
            o(
                &["--rm"],
                "Lo borra al terminar",
                "Remove the container when it exits",
            ),
            o(&["-p", "--publish"], "Publica un puerto", "Publish a port"),
            o(
                &["-v", "--volume"],
                "Monta un volumen",
                "Bind mount a volume",
            ),
            o(
                &["-e", "--env"],
                "Fija una variable de entorno",
                "Set an environment variable",
            ),
            o(&["--name"], "Le da un nombre", "Assign a name"),
            o(
                &["--network"],
                "Lo conecta a una red",
                "Connect to a network",
            ),
            o(
                &["-w", "--workdir"],
                "Carpeta de trabajo dentro",
                "Working directory inside the container",
            ),
            o(
                &["--entrypoint"],
                "Cambia el punto de entrada",
                "Override the entrypoint",
            ),
        ],
    },
    Sub {
        name: "exec",
        desc: (
            "Ejecuta una orden en un contenedor en marcha",
            "Execute a command in a running container",
        ),
        options: &[
            o(
                &["-it"],
                "Interactivo con terminal",
                "Interactive with a TTY",
            ),
            o(&["-u", "--user"], "Como este usuario", "Run as this user"),
            o(
                &["-w", "--workdir"],
                "Carpeta de trabajo dentro",
                "Working directory inside the container",
            ),
            o(
                &["-e", "--env"],
                "Fija una variable de entorno",
                "Set an environment variable",
            ),
        ],
    },
    Sub {
        name: "build",
        desc: ("Construye una imagen", "Build an image"),
        options: &[
            o(
                &["-t", "--tag"],
                "Nombre y etiqueta de la imagen",
                "Name and tag the image",
            ),
            o(
                &["-f", "--file"],
                "Usa este Dockerfile",
                "Path to the Dockerfile",
            ),
            o(&["--no-cache"], "Sin usar la caché", "Do not use the cache"),
            o(
                &["--build-arg"],
                "Fija un argumento de construcción",
                "Set a build-time variable",
            ),
            o(
                &["--platform"],
                "Para esta plataforma",
                "Set the target platform",
            ),
            o(&["--target"], "Hasta esta etapa", "Build up to this stage"),
        ],
    },
    Sub {
        name: "logs",
        desc: (
            "Muestra la salida de un contenedor",
            "Fetch the logs of a container",
        ),
        options: &[
            o(
                &["-f", "--follow"],
                "Sigue la salida en vivo",
                "Follow log output",
            ),
            o(
                &["-n", "--tail"],
                "Solo las últimas líneas",
                "Number of lines from the end",
            ),
            o(&["-t", "--timestamps"], "Con la hora", "Show timestamps"),
            o(&["--since"], "Desde un momento", "Show logs since a time"),
        ],
    },
    Sub {
        name: "images",
        desc: ("Lista las imágenes", "List images"),
        options: &[
            o(
                &["-a", "--all"],
                "También las intermedias",
                "Show all images",
            ),
            o(&["-q", "--quiet"], "Solo los ids", "Only display IDs"),
        ],
    },
    s("pull", "Descarga una imagen", "Download an image"),
    s("push", "Sube una imagen", "Upload an image"),
    s(
        "start",
        "Arranca contenedores parados",
        "Start stopped containers",
    ),
    Sub {
        name: "stop",
        desc: ("Para contenedores", "Stop running containers"),
        options: &[o(
            &["-t", "--time"],
            "Segundos de espera antes de matarlo",
            "Seconds to wait before killing",
        )],
    },
    s("restart", "Reinicia contenedores", "Restart containers"),
    Sub {
        name: "rm",
        desc: ("Borra contenedores", "Remove containers"),
        options: &[
            o(
                &["-f", "--force"],
                "También los que están en marcha",
                "Force removal of running containers",
            ),
            o(
                &["-v", "--volumes"],
                "Y sus volúmenes anónimos",
                "Remove anonymous volumes",
            ),
        ],
    },
    Sub {
        name: "rmi",
        desc: ("Borra imágenes", "Remove images"),
        options: &[o(
            &["-f", "--force"],
            "Aunque las use un contenedor",
            "Force removal",
        )],
    },
    s(
        "compose",
        "Gestiona aplicaciones de varios contenedores",
        "Manage multi-container applications",
    ),
    s("kill", "Mata contenedores", "Kill running containers"),
    s(
        "inspect",
        "Muestra los detalles de un objeto",
        "Display detailed information",
    ),
    s(
        "cp",
        "Copia archivos entre contenedor y equipo",
        "Copy files between container and host",
    ),
    s(
        "tag",
        "Pone otro nombre a una imagen",
        "Create a tag for an image",
    ),
    s(
        "login",
        "Inicia sesión en un registro",
        "Log in to a registry",
    ),
    s(
        "logout",
        "Cierra sesión en un registro",
        "Log out from a registry",
    ),
    s("network", "Gestiona las redes", "Manage networks"),
    s("volume", "Gestiona los volúmenes", "Manage volumes"),
    s(
        "container",
        "Gestiona los contenedores",
        "Manage containers",
    ),
    s("image", "Gestiona las imágenes", "Manage images"),
    Sub {
        name: "system",
        desc: (
            "Gestiona el sistema (espacio, limpieza)",
            "Manage the system (disk usage, prune)",
        ),
        options: &[],
    },
    s("stats", "Uso de recursos en vivo", "Live resource usage"),
    s(
        "top",
        "Procesos de un contenedor",
        "Running processes of a container",
    ),
    s(
        "info",
        "Información del sistema",
        "Display system-wide information",
    ),
    s("version", "Muestra la versión", "Show the version"),
    s(
        "machine",
        "Gestiona la máquina virtual (Podman)",
        "Manage the virtual machine (Podman)",
    ),
    s("pod", "Gestiona pods (Podman)", "Manage pods (Podman)"),
];

#[cfg(test)]
mod tests {
    /// Las tablas están bien escritas: sin subórdenes repetidas, opciones que empiezan por
    /// `-` y textos en los dos idiomas.
    #[test]
    fn tablas_bien_formadas() {
        for command in ["git", "brew", "pnpm", "yarn", "docker", "podman"] {
            let table = super::table(command).unwrap();
            let mut seen = std::collections::HashSet::new();
            for sub in table {
                assert!(seen.insert(sub.name), "{command} {} repetida", sub.name);
                assert!(!sub.desc.0.is_empty() && !sub.desc.1.is_empty());
                let mut names = std::collections::HashSet::new();
                for opt in sub.options {
                    assert!(!opt.desc.0.is_empty() && !opt.desc.1.is_empty());
                    for name in opt.names {
                        assert!(name.starts_with('-'), "{command} {} {name}", sub.name);
                        assert!(
                            names.insert(*name),
                            "{command} {} {name} repetida",
                            sub.name
                        );
                    }
                }
            }
        }
        assert!(super::table("npm").is_none());
    }
}
