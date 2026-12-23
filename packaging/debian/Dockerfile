FROM rust:1.95-trixie@sha256:f49565f188ee00bc2a18dd418183f2c5f23ef7d6e691890517ed341a598f67c3 AS builder
RUN apt-get update && apt-get install -y --no-install-recommends \
    cmake espeak-ng sox clang libclang-dev libpipewire-0.3-dev dpkg-dev fish desktop-file-utils \
    && rm -rf /var/lib/apt/lists/*
# CPU-only whisper.cpp v1.9.6. Disable host-specific ISA so the Debian amd64
# binary also runs on machines without AVX. The checksum covers the pinned commit archive.
ADD --checksum=sha256:4d46e659151f31535b3947e322a58b0c604d3cbe93dfb284294e989a19d25ad7 https://codeload.github.com/ggml-org/whisper.cpp/tar.gz/96ec4d9823e9d0211944172da35f9f29134af990 /tmp/whisper.tar.gz
RUN mkdir /tmp/whisper && tar -xzf /tmp/whisper.tar.gz --strip-components=1 -C /tmp/whisper \
    && cmake -S /tmp/whisper -B /tmp/whisper/build -DCMAKE_BUILD_TYPE=Release \
        -DBUILD_SHARED_LIBS=OFF -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_SERVER=OFF \
        -DGGML_NATIVE=OFF -DGGML_SSE42=OFF -DGGML_AVX=OFF -DGGML_AVX2=OFF \
        -DGGML_F16C=OFF -DGGML_FMA=OFF -DGGML_BMI2=OFF -DGGML_OPENMP=OFF \
    && cmake --build /tmp/whisper/build --target whisper-cli --parallel 4 \
    && install -Ds /tmp/whisper/build/bin/whisper-cli /opt/whisper/whisper-cli \
    && install -m644 /tmp/whisper/LICENSE /opt/whisper/whisper-cpp-LICENSE \
    && rm -rf /tmp/whisper /tmp/whisper.tar.gz
RUN espeak-ng -v de -s 150 -w /tmp/stimme.wav 'Guten Morgen. Wie geht es dir? Mein Name ist Anna. Ich wohne in Berlin.' \
    && sox /tmp/stimme.wav -b 16 -c 1 -r 16000 /opt/whisper/smoketest.wav && rm /tmp/stimme.wav
ENV CARGO_HOME=/cache/cargo CARGO_TARGET_DIR=/cache/target
ENTRYPOINT ["fish", "/rezept/paket.fish"]

FROM debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979 AS acceptance
RUN apt-get update && apt-get install -y --no-install-recommends \
    fish xvfb xauth xdotool desktop-file-utils dbus-x11 libglib2.0-bin procps python3 python3-dbus haskell-status-notifier-item-utils \
    && useradd --create-home --shell /bin/sh testnutzer
COPY --from=builder /opt/whisper/smoketest.wav /opt/test/stimme.wav
ENTRYPOINT ["fish", "/rezept/abnahme.fish"]
