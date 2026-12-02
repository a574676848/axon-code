FROM rust:1.98-alpine AS builder
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p axon-push-relay

FROM alpine:3.21
RUN adduser -D -H axon
USER axon
COPY --from=builder /src/target/release/axon-push-relay /usr/local/bin/axon-push-relay
EXPOSE 8444
ENTRYPOINT ["axon-push-relay"]
CMD ["--bind", "0.0.0.0:8444"]
