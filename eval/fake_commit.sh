#!/bin/sh
# Fake-Harness fuer den Selbsttest: wendet die Referenzloesung an und committet sie auf einem
# neuen Branch, wie es Agenten mit Git-Regeln tun. Der Runner muss den Diff trotzdem sehen.
set -e
git switch -q -c fix/agent
git apply --whitespace=nowarn "$1"
git add -A
git -c user.name=eval -c user.email=eval@localhost commit -q -m agent
