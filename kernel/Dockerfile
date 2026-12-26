# SOMA guest-kernel builder image.
# The base image is pinned by content digest and the packages by one day of Ubuntu's
# snapshot service, so the compiler, binutils, and make stay the reviewed ones after
# Ubuntu publishes newer builds.  build.sh records the resulting builder image
# identity and fails closed if the toolchain versions drift from source.json.

# The snapshot service answers over HTTPS only and the base image has no certificate
# authorities.  They come from this stage as one file: installing them below from
# today's archive would bring newer libraries than the snapshot holds.
FROM ubuntu@sha256:33ceb71981b602c1a7443a53469e4dba065f7503eab3078a2d7a57a2ab987517 AS certificates
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends ca-certificates

FROM ubuntu@sha256:33ceb71981b602c1a7443a53469e4dba065f7503eab3078a2d7a57a2ab987517

ENV DEBIAN_FRONTEND=noninteractive
ARG APT_SNAPSHOT=20261101T000000Z
COPY --from=certificates /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
RUN sed -i "s|^URIs: .*|URIs: https://snapshot.ubuntu.com/ubuntu/${APT_SNAPSHOT}/|" /etc/apt/sources.list.d/ubuntu.sources \
 && apt-get update -qq \
 && apt-get install -y -qq --no-install-recommends \
      bc \
      binutils \
      bison \
      ca-certificates \
      flex \
      gcc \
      libc6-dev \
      libelf-dev \
      libssl-dev \
      make \
      perl \
      python3 \
      xz-utils \
 && apt-get clean

WORKDIR /work
