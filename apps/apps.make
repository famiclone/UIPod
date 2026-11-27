# Slimmed apps.make for UIPod PR 1.4 (legacy genlang / features.txt / core_asmdefs removed)

INCLUDES += -I$(APPSDIR) $(patsubst %,-I$(APPSDIR)/%,$(subst :, ,$(APPEXTRA)))
SRC += $(call preprocess, $(APPSDIR)/SOURCES)
