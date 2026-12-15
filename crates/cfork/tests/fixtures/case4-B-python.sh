python3 - <<'EOF'
def r(p, a, b):
    t=open(p).read()
    open(p,'w').write(t.replace(a,b))
V='src/app/dashboard/users/users-view.tsx'
r(V, 'Trash2', 'Shield, Trash2')
D='src/app/dashboard/users/user-dialogs.tsx'
r(D, 'DeleteUserDialog', 'DeleteUsersDialog')
EOF
cat src/components/ui/segmented.tsx | head -40; ls node_modules/.bin | grep -i prettier
npx tsc --noEmit | head; npx eslint src/components/ui src/app/dashboard/users
