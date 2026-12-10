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

/// Una suborden de git por su nombre.
pub fn git_sub(name: &str) -> Option<&'static Sub> {
    GIT.iter().find(|s| s.name == name)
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
