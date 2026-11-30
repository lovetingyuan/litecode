pub mod args;
pub mod path_env;
pub mod protocol;

pub const VERSION: &str = env!("LITECODE_VERSION");

pub fn help_text() -> String {
    format!(
        concat!(
            "LiteCode {}\n",
            "\n",
            "Usage: litecode [options] [paths...]\n",
            "\n",
            "Options:\n",
            "  -g, --goto <file:line[:column]>  Open a file at the path on the specified line and column.\n",
            "  -n, --new-window                 Force to open a new window.\n",
            "  -r, --reuse-window               Force to open a file or folder in an already opened window.\n",
            "  -v, --version                    Print version.\n",
            "  -h, --help                       Print usage.\n",
        ),
        VERSION
    )
}
