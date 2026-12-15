cfork tell management "From A: In users-view.tsx controls call show({ field: value }), which goes to page 1."
cfork tell look "FormMessage notice in users-view.tsx and the messages in user-dialogs.tsx, settings and profile go away."
cfork status; git diff --stat
S=../scratch; cd $S; sed -i "s/Status/Status exact/" users.mjs; node users.mjs | grep -E "FAIL|sort status|reload|clear search|console"
