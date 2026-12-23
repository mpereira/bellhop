# The server. `docker-compose.yml` starts it together with Postgres.
FROM rust:1.100-slim AS build
WORKDIR /bellhop
COPY . .
RUN cargo build --release --locked -p bellhop-server

FROM debian:trixie-slim
RUN useradd --system bellhop && mkdir /var/lib/bellhop && chown bellhop /var/lib/bellhop
COPY --from=build /bellhop/target/release/bellhop-server /usr/local/bin/
USER bellhop
ENTRYPOINT ["bellhop-server", "--config", "/etc/bellhop.toml"]
CMD ["serve"]
