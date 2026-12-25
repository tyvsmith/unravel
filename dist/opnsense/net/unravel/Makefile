PLUGIN_NAME=		unravel
PLUGIN_VERSION=	0.10
PLUGIN_COMMENT=		Monitor WAN latency and manage unRAVEL
.if ${UNRAVEL_CONTROL:Uno} == yes
PLUGIN_DEPENDS=		unravel-experimental os-cake
.else
PLUGIN_DEPENDS=		unravel
.endif
PLUGIN_LICENSE=		BSD2CLAUSE

.include "../../Mk/plugins.mk"

# plugins.mk records the installed dependency version in the manifest.
DAEMON_PACKAGE=		${PLUGIN_DEPENDS:[1]}-0.7.0.20261222_4
SED_REPLACE+=		-e "s=%%DAEMON_PACKAGE%%=${DAEMON_PACKAGE}=g"

manifest: check-daemon
.PHONY: check-daemon
check-daemon:
	@test "$$(${PKG} which -q ${LOCALBASE}/bin/unravel)" = "${DAEMON_PACKAGE}" || \
	    { echo "Install ${DAEMON_PACKAGE} on the builder first" >&2; exit 1; }
