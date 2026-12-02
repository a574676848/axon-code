FROM rust:1.98-alpine AS builder
RUN apk add --no-cache musl-dev
WORKDIR /src
COPY . .
RUN cargo build --release --locked -p axon-relay

FROM alpine:3.21
RUN adduser -D -H axon
USER axon
COPY --from=builder /src/target/release/axon-relay /usr/local/bin/axon-relay
EXPOSE 8443 3478/udp
ENTRYPOINT ["axon-relay"]
CMD ["--bind", "0.0.0.0:8443", "--udp-reflect-bind", "0.0.0.0:3478"]
