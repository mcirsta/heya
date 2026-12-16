#!/bin/bash
# usage: run.sh DIR  -- occlusion scenarios, synthetic windows only
cd "$1"
for a in "1 3 -1 1 0 0" "0 10 7 1 0 0" "0 10 7 0 0 0" "0 6 4 1 1 0" "0 8 6 1 0 1500" "1 3 -1 0 0 0"; do
 echo "## alpha/secs/raise/activate/cover/block = $a"; ./occl $a 2>&1 | grep -v IMK; done
