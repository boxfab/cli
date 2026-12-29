# @boxfab/cli

Official npm launcher for the native **BoxFab CLI** (`boxfab`).

On first invocation, `@boxfab/cli` downloads the prebuilt platform binary from
[BoxFab CLI GitHub Releases](https://github.com/boxfab/cli/releases), verifies its SHA-256 checksum
against `SHA256SUMS.txt`, and caches it locally for instant subsequent runs.

## Quick Start

```bash
npx -y @boxfab/cli auth login
npx -y @boxfab/cli sandbox create --template base --shell
npx -y @boxfab/cli mcp install claude-code
```

Or install globally:

```bash
npm install -g @boxfab/cli
boxfab --help
```

## License

MIT — see [LICENSE](./LICENSE).
