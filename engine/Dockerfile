# Arivien engine: one static-ish Rust program, built in a throw-away stage.
FROM rust:1-slim-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY static ./static
RUN cargo build --release --locked --bin arivien-engine --bin arivien-simulate

FROM debian:bookworm-slim
# tzdata: log lines use the box's local time (TZ in docker-compose.yml).
RUN apt-get update \
 && apt-get install -y --no-install-recommends tzdata \
 && rm -rf /var/lib/apt/lists/*
COPY --from=build /src/target/release/arivien-engine /src/target/release/arivien-simulate /usr/local/bin/

# Run as an unprivileged user. Access to the relay hardware (/dev/gpiochip*,
# /dev/ttyUSB*) is granted per box with group_add in compose.hailo.yml /
# compose.jetson.yml, not by running as root.
RUN useradd --uid 1000 --no-create-home --shell /usr/sbin/nologin arivien \
 && mkdir -p /data && chown arivien:arivien /data
USER arivien

EXPOSE 8080
VOLUME ["/data"]
HEALTHCHECK --interval=30s --timeout=5s CMD ["arivien-engine", "--healthcheck"]
CMD ["arivien-engine", "--config", "/config/arivien.yml"]
