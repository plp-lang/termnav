# Termnav

Termnav is a terminal application written in Rust. It supports two modes: a command-line interface (CLI) and a text-based user interface (TUI).

Termnav provides an interface to the CFT ABS banking system. It communicates with the system through the 2MCA platform API using the [`as2mca-api`](https://github.com/plp-lang/as2mca-api-rs) Rust library.

## Commit messages

- Follow [Conventional Commits 1.0.0](https://www.conventionalcommits.org/en/v1.0.0/): `<type>[optional scope]: <description>`.
- Use a concise English description. Add a body when more context is needed, and mark breaking changes with `!` or a `BREAKING CHANGE:` footer.
