# Matches the command line of a `cargo run` Nōtrino binary: argv[0] ends in target/release|debug/notrino.
# Anchored at the start so editors, pagers, debuggers and notrino-helper are left alone.
NOTRINO_CARGO_BIN_RE='^([^ ]*/)?target/(release|debug)/notrino( |$)'

# notrino_cmdline_matches "<command line>" -> 0 if it is such a binary
notrino_cmdline_matches() {
  [[ "$1" =~ $NOTRINO_CARGO_BIN_RE ]]
}
