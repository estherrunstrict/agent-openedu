FROM rust:1.100-slim AS builder
WORKDIR /src
COPY . .
RUN cargo build --release -p app --bin tutor-agent

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates && rm -rf /var/lib/apt/lists/*
COPY --from=builder /src/target/release/tutor-agent /usr/local/bin/tutor-agent
COPY migrations /app/migrations
WORKDIR /app
EXPOSE 3000
CMD ["tutor-agent", "serve", "--port", "3000"]
