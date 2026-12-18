# Optional staging for a Wayland desktop. Cargo alone builds the executable.
PREFIX ?= $(HOME)/.local
CARGO ?= cargo
CARGO_TARGET_DIR ?= target
CARGO_FLAGS ?=

ICON_SIZES := 16 22 24 32 48 64 128
HICOLOR = $(DESTDIR)$(PREFIX)/share/icons/hicolor

.PHONY: all test install icons

all:
	$(CARGO) build --release --locked --offline --target-dir "$(CARGO_TARGET_DIR)" $(CARGO_FLAGS)

test:
	$(CARGO) test --release --workspace --offline --locked --target-dir "$(CARGO_TARGET_DIR)" $(CARGO_FLAGS)

# Maintainer target only. The rasters ship with the source.
icons:
	mkdir -p packaging/icons
	set -e; for size in $(ICON_SIZES); do \
		rsvg-convert -w $$size -o packaging/icons/$$size.png packaging/locket.svg; \
	done

install: all
	install -Dm755 "$(CARGO_TARGET_DIR)/release/locket" "$(DESTDIR)$(PREFIX)/bin/locket"
	install -Dm644 packaging/locket.svg "$(HICOLOR)/scalable/apps/locket.svg"
	set -e; for size in $(ICON_SIZES); do \
		install -Dm644 packaging/icons/$$size.png "$(HICOLOR)/$${size}x$${size}/apps/locket.png"; \
	done
	if [ -z "$(DESTDIR)" ] && command -v gtk-update-icon-cache >/dev/null; then \
		gtk-update-icon-cache --force --ignore-theme-index "$(HICOLOR)"; \
	fi
	# Generic xdg-open treats quotes as part of the command name. Keep
	# quoting only for installation paths that may need it.
	sed -e 's|^TryExec=.*|TryExec=$(PREFIX)/bin/locket|' \
	    -e 's|^Exec=.*|Exec="$(PREFIX)/bin/locket" %f|' \
	    -e 's|^Exec="\([[:alnum:]_./+-]*\)" |Exec=\1 |' \
	    packaging/locket.desktop > "$(CARGO_TARGET_DIR)/locket.desktop"
	install -Dm644 "$(CARGO_TARGET_DIR)/locket.desktop" "$(DESTDIR)$(PREFIX)/share/applications/locket.desktop"
