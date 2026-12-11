# The server in the bundle `dx bundle --package web --platform web --release`
# writes links glibc, so build it where glibc is no newer than Debian 13's 2.41.
FROM gcr.io/distroless/cc-debian13:nonroot@sha256:147226966a55b5d45e282d5c504872f2b0abcc2ef2a3a7eba44f8e175f872bdd
WORKDIR /app
COPY target/dx/web/release/web/ ./
CMD ["/app/server"]
