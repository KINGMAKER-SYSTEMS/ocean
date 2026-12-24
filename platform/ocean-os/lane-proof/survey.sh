# usage: survey.sh <busy loops> <rounds>
cargo test --locked --workspace --no-fail-fast --no-run 2>&1 | tail -2
for i in $(seq 1 $1); do (while :; do :; done) & LOAD="$LOAD $!"; done
for round in $(seq 1 $2); do
  t=$SECONDS
  cargo test --locked --workspace --no-fail-fast > /tmp/round 2>&1
  echo "=== round $round of $2, $1 busy loops on $(nproc) cores: exit $? after $((SECONDS - t)) s"
  awk '/^test result/{for(i=1;i<=NF;i++){if($(i+1)=="passed;")p+=$i; if($(i+1)=="failed;")f+=$i}} END{print p,"passed",f,"failed"}' /tmp/round
  grep -aE "\.\.\. FAILED|^error: test failed" /tmp/round
  awk '/^failures:$/{on=1} on{print} /^test result: FAILED/{on=0}' /tmp/round | cut -c1-600 | head -150
done
kill $LOAD
exit 0
