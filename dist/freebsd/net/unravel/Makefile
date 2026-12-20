PORTNAME=	unravel
DISTVERSION=	0.7.0.20261219
CATEGORIES=	net
MASTER_SITES=
MASTER_SITE_BACKUP=
DISTNAME=	${PORTNAME}-${SOURCE_REV}

MAINTAINER=	ports@FreeBSD.org
COMMENT=	Estimate WAN shaping rates from traffic and latency measurements
WWW=		https://github.com/tyvsmith/unravel

LICENSE=	MPL20
LICENSE_FILE=	${WRKSRC}/LICENSE

ONLY_FOR_ARCHS=	amd64
USES=		cargo
USE_RC_SUBR=	unravel

# Generated alongside distinfo by prepare-distfile.sh.
.include "source.mk"

# The archive contains Cargo's source replacement config and vendored crates.
CARGO_CONFIGURE=	no
CARGO_BUILD_ARGS=	--frozen --config 'profile.release.panic="unwind"'
CARGO_TEST_ARGS=	--frozen
CARGO_FEATURES=		--no-default-features toml irtt lua-vendored

.if ${UNRAVEL_CONTROL:Uno} == yes
PKGNAMESUFFIX=		-experimental
CONFLICTS_INSTALL=	unravel
CARGO_FEATURES+=	dummynet-control
.else
CONFLICTS_INSTALL=	unravel-experimental
.endif

# Keep the FreeBSD-only helper out of the default Cargo targets.
pre-build:
	${MKDIR} ${WRKSRC}/src/bin
	${CP} ${FILESDIR}/unravel-binding.rs ${WRKSRC}/src/bin/

do-install:
	${MKDIR} ${STAGEDIR}${PREFIX}/libexec ${STAGEDIR}${DATADIR}
	${INSTALL_PROGRAM} ${CARGO_TARGET_DIR}/${WITH_DEBUG:Ddebug:Urelease}/unravel-binding \
		${STAGEDIR}${PREFIX}/libexec
	${INSTALL_PROGRAM} ${CARGO_TARGET_DIR}/${WITH_DEBUG:Ddebug:Urelease}/unravel \
		${STAGEDIR}${PREFIX}/bin
	${INSTALL} -m 0600 ${FILESDIR}/unravel.toml.sample \
		${STAGEDIR}${PREFIX}/etc
	${INSTALL_DATA} ${WRKSRC}/dist/laws/cake.lua ${STAGEDIR}${DATADIR}

.include <bsd.port.mk>
