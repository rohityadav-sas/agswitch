#!/bin/bash
# Fedora integration test with two independent oo7 keyrings and a real TTY.
# Requires dbus-run-session, oo7-daemon, secret-tool and python3-pexpect.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --locked --release
root=$(mktemp -d)
trap 'rm -r -- "$root"' EXIT
for pc in source destination; do
    mkdir -m700 "$root/$pc"
    env -i HOME="$root/$pc" XDG_RUNTIME_DIR="$root/$pc" PATH=/usr/bin:/bin \
        AG="$PWD/target/release/ag" dbus-run-session -- bash -euo pipefail <<'TEST'
cd "$HOME"
printf test-password | /usr/libexec/oo7-daemon --login >daemon.log 2>&1 &
daemon=$!
trap 'kill "$daemon" || true' EXIT
gdbus wait --session --timeout 10 org.freedesktop.secrets
kill -0 "$daemon"
python3 - <<'PY'
import json, os, pexpect, subprocess
from pathlib import Path
ag=os.environ['AG']
backup=Path('../my accounts.agx')
password='sample-long-passphrase'
source=Path.cwd().name=='source'
local=Path('.local/share/agswitch/accounts.json')
def put(service,user,value):
    subprocess.run(['secret-tool','store','--label=test','service',service,'username',user],input=value,text=True,check=True)
def get(service,user):
    return subprocess.check_output(['secret-tool','lookup','service',service,'username',user],text=True)
def run(command, path, answers, expected, ok=True):
    p=pexpect.spawn(ag,[command,str(path)],encoding='utf-8',timeout=15)
    for answer in answers:
        p.expect_exact('passphrase')
        p.sendline(answer)
    p.expect(pexpect.EOF)
    output=p.before
    p.close()
    assert expected in output and (p.exitstatus==0)==ok, (expected,output)
    assert password not in output and 'dummy-' not in output
def credential(user):
    data=dict(id_token_email=user,token=dict(refresh_token='dummy-'+user,access_token='fake'))
    if user.startswith('two'):
        data.update(unified=True,auth_method='consumer')
    return json.dumps(data)
put('gemini','antigravity','leave-me-alone')
if source:
    local.parent.mkdir(parents=True)
    emails=['one@test.invalid','two@test.invalid']
    local.write_text(json.dumps(dict(accounts=[dict(email=e,order=i) for i,e in enumerate(emails)])))
    for e in emails:
        put('agswitch','account:'+e,credential(e))
    run('export',backup,[password,'other'],'do not match',False)
    assert not backup.exists()
    run('export',backup,[password,password],'Exported 2')
    assert backup.stat().st_mode & 0o777 == 0o600
    assert b'test.invalid' not in backup.read_bytes() and b'dummy-' not in backup.read_bytes()
    run('export',backup,[],'already exists',False)
else:
    run('import',backup,['wrong passphrase'],'wrong passphrase',False)
    damaged=Path('bad.agx')
    b=bytearray(backup.read_bytes())
    b[-1]^=1
    damaged.write_bytes(b)
    run('import',damaged,[password],'damaged backup',False)
    assert not local.exists()
    # A local keyring entry missing from the index must not be overwritten.
    state=Path('.cache/agswitch/state.json')
    state.parent.mkdir(parents=True,exist_ok=True)
    state.write_text(json.dumps({'accounts':{'two@test.invalid':{'reauth_required':True}}}))
    put('agswitch','account:two@test.invalid','local-orphan')
    run('import',backup,[password],'unindexed credential',False)
    assert get('agswitch','account:two@test.invalid')=='local-orphan'
    assert 'two@test.invalid' in json.loads(state.read_text())['accounts']
    assert not local.exists()
    subprocess.run(['secret-tool','clear','service','agswitch','username','account:two@test.invalid'],check=True)
    run('import',backup,[password],'Imported 2')
    assert 'two@test.invalid' not in json.loads(state.read_text())['accounts']
    for e in ['one@test.invalid','two@test.invalid']:
        assert json.loads(get('agswitch','account:'+e))==json.loads(credential(e))
    changed=credential('one@test.invalid').replace('dummy-', 'new-')
    subprocess.run(['secret-tool','clear','service','agswitch','username','account:one@test.invalid'],check=True)
    put('agswitch','account:one@test.invalid',changed)
    assert get("agswitch","account:one@test.invalid")==changed, "fixture update failed before second import"
    run('import',backup,[password],'Skipped 2')
    assert get('agswitch','account:one@test.invalid')==changed
    assert 'dummy-' not in local.read_text()
    rows=json.loads(subprocess.check_output([ag,'--cached','--json']))
    assert [x['email'] for x in rows]==['one@test.invalid','two@test.invalid']
assert get('gemini','antigravity')=='leave-me-alone'
print(Path.cwd().name,'passed')
PY
TEST
done
