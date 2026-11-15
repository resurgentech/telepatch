Recorded deb822 source files of the distros' own base images, byte for byte,
on 2026-11-15 (amd64; the image layers fetched from the Docker Hub registry):

| file | image | path in the image |
|---|---|---|
| `ubuntu-24.04.sources` | `ubuntu:24.04` | `/etc/apt/sources.list.d/ubuntu.sources` |
| `ubuntu-26.04.sources` | `ubuntu:26.04` | `/etc/apt/sources.list.d/ubuntu.sources` |
| `debian-12.sources` | `debian:bookworm` | `/etc/apt/sources.list.d/debian.sources` |
| `debian-13.sources` | `debian:trixie` | `/etc/apt/sources.list.d/debian.sources` |

The Debian files carry a `# http://snapshot...` comment between `Types:` and
`URIs:` inside each stanza; `tests/distro_repos.rs` checks it survives.
