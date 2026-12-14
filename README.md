# withenv - a tool for making `.env` files just work

## Problem statement
Some apps accept `.env` files, some don't. Some prioritize `.env.local` above `.env`, some don't. It is annoying.

## Solution
A small tool that loads a specified `.env` file into actual environment variables and `exec`s your command:

```sh
withenv /path/to/.env your-command --some-opts
```

Because `withenv` replaces itself in-place via `exec`, you can compose multiple `.env` files by chaining `withenv` invocations with full control over precedence and flags:

```sh
# Load .env.base, then override with .env.local
withenv .env.base withenv .env.local your-command --some-opts

# Start from a clean environment (keeping core vars like PATH/HOME/USER),
# load .env.local, and fill in missing defaults from .env.defaults
withenv -i .env.local withenv -n .env.defaults your-command
```

## Usage

```text
withenv [OPTIONS] <ENV_FILE> <COMMAND> [ARGS...]

Options:
  -n, --no-override             Do not override existing environment variables
  -i, --ignore-environment      Clear environment except core variables
                                (PATH, HOME, USER, LOGNAME, SHELL, TERM, TMPDIR, LANG, LC_ALL)
  -I, --ignore-all-environment  Start with a completely empty environment
  -h, --help                    Print help information
  -V, --version                 Print version information
  --                            Stop parsing options
```
