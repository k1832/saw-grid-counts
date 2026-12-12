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

.PHONY: all check clean distclean

all: $(MAIN).pdf

$(MAIN).pdf: $(SOURCES)
	$(TEX) $(MAIN)
	-$(BIB) $(MAIN)
	$(TEX) $(MAIN)
	-$(BIB) $(MAIN)
	$(TEX) $(MAIN)
	$(TEX) $(MAIN)

check: $(MAIN).pdf
	./check.sh $(MAIN).log

clean:
	rm -f $(MAIN).aux $(MAIN).bbl $(MAIN).blg $(MAIN).log $(MAIN).out \
	      $(MAIN).toc $(MAIN).fls $(MAIN).fdb_latexmk sections/*.aux

distclean: clean
	rm -f $(MAIN).pdf
