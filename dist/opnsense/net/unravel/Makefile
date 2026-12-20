PLUGIN_NAME=		unravel
PLUGIN_VERSION=		0.1
PLUGIN_COMMENT=		Monitor WAN latency and manage unRAVEL
.if ${UNRAVEL_CONTROL:Uno} == yes
PLUGIN_DEPENDS=		unravel-experimental os-cake
.else
PLUGIN_DEPENDS=		unravel
.endif
PLUGIN_LICENSE=		BSD2CLAUSE

.include "../../Mk/plugins.mk"
