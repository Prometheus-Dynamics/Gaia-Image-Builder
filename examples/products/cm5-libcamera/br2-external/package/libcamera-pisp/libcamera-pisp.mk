################################################################################
#
# libcamera-pisp
#
################################################################################

LIBCAMERA_PISP_VERSION = 0.7.1
LIBCAMERA_PISP_SOURCE = libcamera-v$(LIBCAMERA_PISP_VERSION).tar.bz2
LIBCAMERA_PISP_SITE = https://gitlab.freedesktop.org/camera/libcamera/-/archive/v$(LIBCAMERA_PISP_VERSION)
LIBCAMERA_PISP_INSTALL_STAGING = YES
LIBCAMERA_PISP_LICENSE = \
	BSD-2-Clause (raspberrypi), \
	CC-BY-SA-4.0 (doc), \
	CC0-1.0 (meson build system), \
	GPL-2.0 with Linux-syscall-note or BSD-3-Clause (linux kernel headers), \
	GPL-2.0+ (utils), \
	LGPL-2.1+ (library), \
	MIT (qcam/assets/feathericons)
LIBCAMERA_PISP_LICENSE_FILES = \
	LICENSES/BSD-2-Clause.txt \
	LICENSES/BSD-3-Clause.txt \
	LICENSES/CC-BY-SA-4.0.txt \
	LICENSES/CC0-1.0.txt \
	LICENSES/GPL-2.0-only.txt \
	LICENSES/GPL-2.0-or-later.txt \
	LICENSES/LGPL-2.1-or-later.txt \
	LICENSES/Linux-syscall-note.txt \
	LICENSES/MIT.txt

LIBCAMERA_PISP_DEPENDENCIES = \
	host-openssl \
	host-pkgconf \
	host-python-jinja2 \
	host-python-ply \
	host-python-pyyaml \
	libyaml \
	gnutls \
	libpisp \
	libevent \
	udev

LIBCAMERA_PISP_CXXFLAGS = $(TARGET_CXXFLAGS) -faligned-new

LIBCAMERA_PISP_CONF_OPTS = \
	-Dauto_features=disabled \
	-Dandroid=disabled \
	-Ddocumentation=disabled \
	-Dtest=false \
	-Dwerror=false \
	-Dpipelines=rpi/pisp,uvcvideo \
	-Dipas=rpi/pisp \
	-Dcam=enabled \
	-Dv4l2=enabled \
	-Dudev=enabled

# Strip IPA modules before meson install signs them, so Buildroot's final strip
# does not invalidate ipa_rpi_pisp.so.sign.
LIBCAMERA_PISP_STRIP_FIND_CMD = \
	find $(@D)/buildroot-build/src/ipa \
	$(if $(call qstrip,$(BR2_STRIP_EXCLUDE_FILES)), \
		-not \( $(call findfileclauses,$(call qstrip,$(BR2_STRIP_EXCLUDE_FILES))) \) ) \
	-type f -name 'ipa_*.so' -print0

define LIBCAMERA_PISP_BUILD_STRIP_IPA_SO
	$(LIBCAMERA_PISP_STRIP_FIND_CMD) | xargs --no-run-if-empty -0 $(STRIPCMD)
endef

LIBCAMERA_PISP_POST_BUILD_HOOKS += LIBCAMERA_PISP_BUILD_STRIP_IPA_SO

$(eval $(meson-package))
