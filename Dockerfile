# Packages binaries that are already built; publish.yml puts them in dist/.
FROM alpine:3.25

ARG TARGETARCH

LABEL org.opencontainers.image.source="https://github.com/crazyuploader/tracerate" \
      org.opencontainers.image.description="A no-nonsense CLI internet speed tester" \
      org.opencontainers.image.licenses="MIT"

# Alpine already has CA certificates (ca-certificates-bundle). Without a RUN
# step, the ARM64 image builds on an AMD64 machine without emulation.
COPY --chmod=755 dist/${TARGETARCH}/tracerate /usr/local/bin/tracerate

# A number, so that Kubernetes can check runAsNonRoot.
USER 65534:65534

ENTRYPOINT ["tracerate"]
