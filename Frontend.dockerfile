# Frontend: official nginx 1.30.9 (trixie) plus third-party modules compiled
# against the same nginx source. The official image is built with --with-compat,
# so modules built here with --with-compat load in the release binary.
#
# ModSecurity remains Debian's libmodsecurity3t64 runtime with the CRS rules;
# the connector module (ModSecurity-nginx) is compiled against nginx 1.30.9.

# ---- Module builder ----
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS module-builder

ARG NGINX_VERSION=1.30.9
ARG HEADERS_MORE_VERSION=v0.42
ARG LUA_NGINX_VERSION=v0.10.28
ARG MODSECURITY_NGINX_VERSION=v1.0.5
ARG BUILD_JOBS=2

# Build-time Debian mirror overrides for the deb822 .sources format used by trixie.
# Set --build-arg DEBIAN_MIRROR=http://mirror.yandex.ru/debian when the CDN is unreachable.
ARG DEBIAN_MIRROR=http://deb.debian.org/debian
ARG DEBIAN_SECURITY_MIRROR=${DEBIAN_MIRROR}-security

RUN sed -i "s|URIs: http://deb.debian.org/debian$|URIs: ${DEBIAN_MIRROR}|" /etc/apt/sources.list.d/debian.sources && \
    sed -i "s|URIs: http://deb.debian.org/debian-security$|URIs: ${DEBIAN_SECURITY_MIRROR}|" /etc/apt/sources.list.d/debian.sources && \
    apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    curl \
    git \
    libluajit-5.1-dev \
    libmodsecurity-dev \
    libpcre2-dev \
    libssl-dev \
    pkg-config \
    zlib1g-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build
RUN curl -fsSL -o nginx.tar.gz "https://nginx.org/download/nginx-${NGINX_VERSION}.tar.gz" && \
    tar xzf nginx.tar.gz && \
    git clone --depth 1 --branch "${HEADERS_MORE_VERSION}" https://github.com/openresty/headers-more-nginx-module.git && \
    git clone --depth 1 --branch "${LUA_NGINX_VERSION}" https://github.com/openresty/lua-nginx-module.git && \
    git clone --depth 1 --branch "${MODSECURITY_NGINX_VERSION}" https://github.com/owasp-modsecurity/ModSecurity-nginx.git

RUN cd "nginx-${NGINX_VERSION}" && \
    LUAJIT_INC=/usr/include/luajit-2.1 \
    LUAJIT_LIB=/usr/lib/x86_64-linux-gnu \
    ./configure \
      --with-compat \
      --with-cc-opt="-I/usr/include/luajit-2.1" \
      --with-ld-opt="-L/usr/lib/x86_64-linux-gnu -Wl,-rpath,/usr/lib/x86_64-linux-gnu" \
      --add-dynamic-module=/build/headers-more-nginx-module \
      --add-dynamic-module=/build/lua-nginx-module \
      --add-dynamic-module=/build/ModSecurity-nginx && \
    make -j"${BUILD_JOBS}" modules

# ---- Runtime ----
FROM nginx:1.30.9-trixie@sha256:2ece2c0e9b7e6585b9877609bb3d843d8fd336abc61a05b5b11661e313fdc442

ARG NGINX_VERSION=1.30.9
ARG DEBIAN_MIRROR=http://deb.debian.org/debian
ARG DEBIAN_SECURITY_MIRROR=${DEBIAN_MIRROR}-security

RUN sed -i "s|URIs: http://deb.debian.org/debian$|URIs: ${DEBIAN_MIRROR}|" /etc/apt/sources.list.d/debian.sources && \
    sed -i "s|URIs: http://deb.debian.org/debian-security$|URIs: ${DEBIAN_SECURITY_MIRROR}|" /etc/apt/sources.list.d/debian.sources && \
    apt-get update && apt-get install -y --no-install-recommends \
    libluajit-5.1-2 \
    libmodsecurity3t64 \
    modsecurity-crs \
    && cd /tmp \
    && apt-get download lua-resty-core lua-resty-lrucache \
    && mkdir -p /usr/share/lua/5.1 \
    && for deb in lua-resty-core_*.deb lua-resty-lrucache_*.deb; do dpkg-deb -x "$deb" /tmp/resty; done \
    && cp -a /tmp/resty/usr/share/lua/5.1/. /usr/share/lua/5.1/ \
    && rm -rf /tmp/resty /tmp/lua-resty-core_*.deb /tmp/lua-resty-lrucache_*.deb \
    && rm -rf /var/lib/apt/lists/*

COPY --from=module-builder /build/nginx-${NGINX_VERSION}/objs/ngx_http_headers_more_filter_module.so /usr/lib/nginx/modules/
COPY --from=module-builder /build/nginx-${NGINX_VERSION}/objs/ngx_http_lua_module.so /usr/lib/nginx/modules/
COPY --from=module-builder /build/nginx-${NGINX_VERSION}/objs/ngx_http_modsecurity_module.so /usr/lib/nginx/modules/

RUN mkdir -p /etc/nginx/modules-enabled && \
    printf '%s\n' 'load_module /usr/lib/nginx/modules/ngx_http_headers_more_filter_module.so;' \
      > /etc/nginx/modules-enabled/50-mod-http-headers-more-filter.conf && \
    printf '%s\n' 'load_module /usr/lib/nginx/modules/ngx_http_lua_module.so;' \
      > /etc/nginx/modules-enabled/50-mod-http-lua.conf && \
    printf '%s\n' 'load_module /usr/lib/nginx/modules/ngx_http_modsecurity_module.so;' \
      > /etc/nginx/modules-enabled/50-mod-http-modsecurity.conf

RUN mkdir -p /etc/nginx/modsecurity

# Ensure CRS rules are available at /usr/share/modsecurity-crs/rules for modsecurity.conf include.
RUN mkdir -p /usr/share/modsecurity-crs && \
    if [ ! -d /usr/share/modsecurity-crs/rules ]; then \
      if [ -d /etc/modsecurity/crs/rules ]; then \
        ln -s /etc/modsecurity/crs/rules /usr/share/modsecurity-crs/rules; \
      else \
        echo "CRS rules directory not found"; \
        exit 1; \
      fi; \
    fi

RUN rm -f /etc/nginx/conf.d/default.conf

# Nginx only proxies to backend; backend serves all HTML and static assets
COPY frontend/nginx-default.conf /etc/nginx/conf.d/default.conf
COPY frontend/nginx-metrics.conf /etc/nginx/conf.d/metrics.conf
COPY frontend/crs-setup.conf /etc/nginx/modsecurity/crs-setup.conf
COPY frontend/modsecurity.conf /etc/nginx/modsecurity/modsecurity.conf
COPY frontend/nginx.conf /etc/nginx/nginx.conf

EXPOSE 80 8080
