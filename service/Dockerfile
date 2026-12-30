# epoch-stakes-service. Build context: the repo root.
#   docker build -f service/Dockerfile -t epoch-stakes-service .

# -------- Stage 1: Build --------
FROM rust:1.100-bookworm AS build
WORKDIR /src
COPY . .
# The target dir is a cache mount, so copy the binary out in the same step.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    cargo build --release --locked -p epoch-stakes-service \
    && cp target/release/epoch-stakes-service /epoch-stakes-service

# -------- Stage 2: Runtime --------
FROM gcr.io/distroless/cc-debian12:nonroot
COPY --from=build /epoch-stakes-service /usr/local/bin/epoch-stakes-service
EXPOSE 8080
USER nonroot
ENTRYPOINT ["/usr/local/bin/epoch-stakes-service"]
