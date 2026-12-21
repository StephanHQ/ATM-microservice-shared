FROM python:3.11-slim

ARG KASMVNC_VER=1.3.3

# System dependencies for PyQt6, X11/XCB, and font rendering
RUN apt-get update && apt-get install -y --no-install-recommends \
    # Font / text rendering
    libfontconfig1 \
    libfreetype6 \
    fonts-dejavu-core \
    # OpenGL / EGL
    libgl1 \
    libegl1 \
    libglib2.0-0 \
    # X11 / XCB (Qt platform plugin)
    libxkbcommon-x11-0 \
    libxkbcommon0 \
    libdbus-1-3 \
    libxcb-icccm4 \
    libxcb-image0 \
    libxcb-keysyms1 \
    libxcb-randr0 \
    libxcb-render-util0 \
    libxcb-xinerama0 \
    libxcb-xinput0 \
    libxcb-xfixes0 \
    libxcb-shape0 \
    libxcb-cursor0 \
    libxcb-xkb1 \
    libxcb1 \
    libx11-xcb1 \
    libxrender1 \
    libxi6 \
    libxext6 \
    # Lightweight window manager
    openbox \
    # X11 utilities
    x11-utils \
    x11-xserver-utils \
    xauth \
    # For KasmVNC download
    wget \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Install KasmVNC (architecture-aware: works on both amd64 and arm64)
RUN set -eux; \
    ARCH="$(dpkg --print-architecture)"; \
    wget -q "https://github.com/kasmtech/KasmVNC/releases/download/v${KASMVNC_VER}/kasmvncserver_bookworm_${KASMVNC_VER}_${ARCH}.deb" \
         -O /tmp/kasmvnc.deb; \
    apt-get update; \
    apt-get install -y --no-install-recommends /tmp/kasmvnc.deb; \
    rm -f /tmp/kasmvnc.deb; \
    rm -rf /var/lib/apt/lists/*

WORKDIR /app

# 1. Install Python deps
COPY services/finplot_service/requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt

# 2. Copy the service code
COPY services/finplot_service /app/finplot_service

# 3. Copy and set entrypoint
COPY services/finplot_service/entrypoint.sh /usr/local/bin/entrypoint.sh
RUN chmod +x /usr/local/bin/entrypoint.sh

# 4. PYTHONPATH: src/ for app modules, finplot_service/ for common/
ENV PYTHONPATH=/app/finplot_service/src:/app/finplot_service
ENV PYTHONUNBUFFERED=1

WORKDIR /app/finplot_service

# KasmVNC web UI port
EXPOSE 6901

ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]