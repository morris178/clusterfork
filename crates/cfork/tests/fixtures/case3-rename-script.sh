S=../scratch
cfork tell all "I'm renaming the ui component Panel to Surface right now." 2>&1 | tail -2
cat > $S/rename.sh <<'E'
set -e
cd .
[ -f src/components/ui/panel.tsx ] && mv src/components/ui/panel.tsx src/components/ui/surface.tsx
files=$(grep -rlE "\bPanel(Props)?\b|\bPanels / sections|\.panel\b" src docs/PORT.md README.md | grep -v "agent-panel") || true
for f in $files; do
  case $f in *dock-panel*) ;; esac
  perl -pi -e '
    s/\bPanelProps\b/SurfaceProps/g;
    s/\bPanel\b(?!s? ?of)/Surface/g;
  ' "$f"
done
echo "$files"
E
bash $S/rename.sh; git diff | grep "^[+]" | cut -c1-170; git status --short
