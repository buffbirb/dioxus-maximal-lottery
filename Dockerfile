# The server in the bundle `dx bundle --package web --platform web --release`
# writes links glibc, so build it where glibc is no newer than Debian 13's 2.41.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:46bae1955087b0be4992274c775bbc94896c664fad4a45c0ab0cbbb6d4cf47ea
WORKDIR /app
COPY target/dx/web/release/web/ ./
CMD ["/app/server"]
