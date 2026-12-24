# The server. `docker-compose.yml` starts it together with Postgres, and
# `release.yml` takes the download for Linux out of the image. An older Debian
# builds it, because a program needs at least the glibc that it was built with.
FROM rust:1.100.1-slim-bookworm@sha256:47145dcd375f5f2a29b245a79009b5a341c6001cf42e9bff5f5e5ab9f4abf16a AS build
WORKDIR /bellhop
COPY . .
RUN cargo build --release --locked -p bellhop-server

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
LABEL org.opencontainers.image.source=https://github.com/mpereira/bellhop
LABEL org.opencontainers.image.licenses=AGPL-3.0-only
# A fixed number, so that a config file on the computer can belong to this user.
RUN useradd --uid 2355 bellhop && mkdir /var/lib/bellhop && chown bellhop /var/lib/bellhop
COPY --from=build /bellhop/target/release/bellhop-server /usr/local/bin/
USER bellhop
ENTRYPOINT ["bellhop-server", "--config", "/etc/bellhop.toml"]
CMD ["serve"]
