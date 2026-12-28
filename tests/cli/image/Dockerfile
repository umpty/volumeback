FROM alpine:3.22
RUN apk add --no-cache acl attr socat
ARG VERSION BROKEN=
ENV VERSION=$VERSION BROKEN=$BROKEN
LABEL org.opencontainers.image.version=$VERSION.0
COPY run.sh /run.sh
HEALTHCHECK --interval=1s --retries=3 CMD test -f /tmp/ready
CMD ["sh", "/run.sh"]
