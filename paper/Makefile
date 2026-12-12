# Build the paper. `make` produces main.pdf; `make check` fails the build on
# overfull boxes wider than 1pt or on undefined references/citations.
#
# The LaTeX sequence is pdflatex -> bibtex -> pdflatex -> bibtex -> pdflatex
# -> pdflatex: two bibtex runs so that a reference added to a section between
# builds cannot leave a stale .bbl, and a final pdflatex so that page numbers
# in \ref and the bibliography have both settled.

MAIN    := main
TEX     := pdflatex -interaction=nonstopmode -halt-on-error -file-line-error
BIB     := bibtex
SOURCES := $(MAIN).tex macros.tex refs.bib $(wildcard sections/*.tex)

# Figure 2 plots these four tables.  They are generated rather than typed so
# that the closed form in the figure is the one the script computes, and so
# that the script can assert the measured peaks against it: a measured number
# that stopped matching the closed form would fail the build here rather than
# in the figure.  The files are tracked, so a reader without Python still
# builds the paper.
FIGDATA := figures/statecounts-closed.dat figures/statecounts-compact.dat \
           figures/statecounts-partner.dat figures/statecounts-step.dat

.PHONY: all check figdata clean distclean

all: $(MAIN).pdf

$(FIGDATA) &: figures/statecounts.py
	python3 figures/statecounts.py figures

$(MAIN).pdf: $(SOURCES) $(FIGDATA)
	$(TEX) $(MAIN)
	-$(BIB) $(MAIN)
	$(TEX) $(MAIN)
	-$(BIB) $(MAIN)
	$(TEX) $(MAIN)
	$(TEX) $(MAIN)

check: $(MAIN).pdf
	./check.sh $(MAIN).log

figdata: $(FIGDATA)

clean:
	rm -f $(MAIN).aux $(MAIN).bbl $(MAIN).blg $(MAIN).log $(MAIN).out \
	      $(MAIN).toc $(MAIN).fls $(MAIN).fdb_latexmk sections/*.aux

distclean: clean
	rm -f $(MAIN).pdf
