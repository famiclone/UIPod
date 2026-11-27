# Slimmed root.make for UIPod PR 1.4 (host tools, bitmaps, skin_parser, lang & buildzip removed)

include $(TOOLSDIR)/functions.make

DEFINES = -DROCKBOX -DMEMORYSIZE=$(MEMORYSIZE) $(TARGET) \
	-DTARGET_ID=$(TARGET_ID) -DTARGET_NAME=\"$(MODELNAME)\" $(BUILDDATE) \
	$(EXTRA_DEFINES)
INCLUDES = -I$(BUILDDIR) $(TARGET_INC)

CFLAGS = $(INCLUDES) $(DEFINES) $(GCCOPTS)
PPCFLAGS = $(filter-out -g -Dmain=SDL_main,$(CFLAGS))
CORE_LDOPTS = $(GLOBAL_LDOPTS)

TOOLS = $(foreach tool,$(TOOLSET),$(TOOLSDIR)/$(tool))

RBINFO = $(BUILDDIR)/rockbox-info.txt

.SUFFIXES: .rock .codec .map .elf .c .S .o .a

.PHONY: all clean veryclean reconf tags tools bin build info codecs rocks c-core help

ifeq (,$(filter clean veryclean reconf tags help,$(MAKECMDGOALS)))
DEPFILE = $(BUILDDIR)/make.dep
endif

all: $(DEPFILE) build

include $(FIRMDIR)/firmware.make
ifeq (arch_arm,$(ARCH))
  ifeq (,$(filter sonynwz,$(APP_TYPE)))
    include $(ROOTDIR)/lib/unwarminder/unwarminder.make
  endif
endif
ifeq (,$(findstring bootloader,$(APPSDIR)))
  include $(ROOTDIR)/lib/tlsf/libtlsf.make
endif

ifndef APP_TYPE
  include $(ROOTDIR)/lib/libsetjmp/libsetjmp.make
endif

include $(ROOTDIR)/lib/fixedpoint/fixedpoint.make

include $(APPSDIR)/apps.make
include $(ROOTDIR)/lib/rbcodec/rbcodec.make

IS_GREATER := $(shell [ $(MEMORYSIZE) -gt 2 ] && echo true || echo false)
ifeq ($(IS_GREATER),true)
  include $(ROOTDIR)/lib/utf8proc/utf8proc.make
endif

ifneq (,$(findstring sdl,$(APP_TYPE)))
  # SDL application: link the final binary with mutual Rust <-> C archive resolution.
.SECONDEXPANSION:
$(BUILDDIR)/$(BINARY): $$(OBJ) $(FIRMLIB) $(VOICESPEEXLIB) $(CORE_LIBS)
ifeq ($(UNAME), Darwin)
	$(call PRINTS,LD $(BINARY))$(CC) -o $@ $^ $(LDOPTS) $(GLOBAL_LDOPTS) -Wl,$(LDMAP_OPT),$(BUILDDIR)/rockbox.map
else
	$(call PRINTS,LD $(BINARY))$(CC) -o $@ $(filter -Wl%-u%,$(LDOPTS)) -Wl,--start-group $^ $(filter %.a,$(LDOPTS)) -Wl,--end-group $(filter-out %.a -Wl%-u%,$(LDOPTS)) $(GLOBAL_LDOPTS) \
	-Wl,$(LDMAP_OPT),$(BUILDDIR)/rockbox.map
endif
	$(SILENT)$(call objcopy,$@,$@)
endif

ifdef CORE_GCSECTIONS
  ifneq ($(findstring sdl-sim, $(APP_TYPE)), sdl-sim)
    CORE_LDOPTS += -Wl,--gc-sections
  endif
endif

OBJ := $(SRC:.c=.o)
OBJ := $(OBJ:.S=.o)
OBJ := $(call full_path_subst,$(ROOTDIR)/%,$(BUILDDIR)/%,$(OBJ))

build: $(TOOLS) $(BUILDDIR)/$(BINARY) $(CODECS) $(ROCKS) $(RBINFO)

$(RBINFO): $(BUILDDIR)/$(BINARY)
	$(SILENT)echo Creating $(@F)
	$(SILENT)$(TOOLSDIR)/mkinfo.pl $@

$(DEPFILE) dep:
	$(call PRINTS,Generating dependencies)
	$(call mkdepfile,$(DEPFILE)_,$(SRC))
	$(call mkdepfile,$(DEPFILE)_,$(OTHER_SRC:%.lua=))
	$(call mkdepfile,$(DEPFILE)_,$(ASMDEFS_SRC))
	@mv $(DEPFILE)_ $(DEPFILE)

bin: $(DEPFILE) $(TOOLS) $(BUILDDIR)/$(BINARY) $(RBINFO)
rocks: $(DEPFILE) $(TOOLS) $(ROCKS)
codecs: $(DEPFILE) $(TOOLS) $(CODECS)
c-core: $(DEPFILE) $(OBJ) $(FIRMLIB) $(CORE_LIBS) $(CODECS)
tools: $(TOOLS)

-include $(DEPFILE)

veryclean: clean
	$(SILENT)rm -rf $(TOOLS)

clean::
	$(SILENT)echo Cleaning build directory
	$(SILENT)rm -rf TAGS apps firmware tools sim lib \
		*.a rockbox-info.txt $(CLEANOBJS) \
		rockbox.elf rockbox.map rockbox.bin make.dep \
		$(BINARY) rbversion.h

tags:
	$(SILENT)rm -f TAGS
	$(SILENT)etags -o $(BUILDDIR)/TAGS $(filter-out %.o,$(SRC) $(OTHER_SRC))

help:
	@echo "UIPod C audio/DSP/codec build targets:"
	@echo "  all     - builds $(BINARY), .codec plugins, and rockbox-info.txt"
	@echo "  bin     - builds $(BINARY) and rockbox-info.txt"
	@echo "  codecs  - builds .codec audio decoder plugins"
	@echo "  dep     - regenerates make dependency database"
	@echo "  clean   - cleans build directory"
	@echo "  reconf  - reruns tools/configure"

$(BUILDDIR)/%.o: $(ROOTDIR)/%.c
	$(SILENT)mkdir -p $(dir $@)
	$(call PRINTS,CC $(subst $(ROOTDIR)/,,$<))$(CC) $(CFLAGS) -c $< -o $@

$(BUILDDIR)/%.o: $(ROOTDIR)/%.S
	$(SILENT)mkdir -p $(dir $@)
	$(call PRINTS,CC $(subst $(ROOTDIR)/,,$<))$(CC) $(CFLAGS) -c $< -o $@

%.o: %.c
	$(SILENT)mkdir -p $(dir $@)
	$(call PRINTS,CC $(subst $(ROOTDIR)/,,$<))$(CC) $(CFLAGS) -c $< -o $@

%.o: %.S
	$(SILENT)mkdir -p $(dir $@)
	$(call PRINTS,CC $(subst $(ROOTDIR)/,,$<))$(CC) $(CFLAGS) -c $< -o $@

Makefile: $(TOOLSDIR)/configure
ifneq (reconf,$(MAKECMDGOALS))
	$(SILENT)echo "*** tools/configure is newer than Makefile. You should run 'make reconf'."
endif

reconf:
	$(SILENT)$(TOOLSDIR)/configure $(CONFIGURE_OPTIONS)
