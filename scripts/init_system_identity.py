"""Initialize the reserved notification identity in split Casdoor/PrivChat databases.

Run from the repository root. Defaults to a read-only check; --apply writes.
Dependencies: pip install 'psycopg[binary]'. Connection strings stay in .env/env.
Existing identities are verified, never overwritten. Does not change schemas.
"""
import argparse
import os
from pathlib import Path
import secrets
import sys
import tomllib
import uuid

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / '.artifacts' / 'db-tools'))
import psycopg


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--apply', action='store_true')
    args = parser.parse_args()
    env = dict(os.environ)
    for line in (ROOT / '.env').read_text(encoding='utf-8-sig').splitlines():
        if '=' in line and not line.lstrip().startswith('#'):
            key, value = line.split('=', 1)
            env.setdefault(key.strip(), value.strip().strip('\"\''))
    config = tomllib.loads((ROOT / 'config.toml').read_text(encoding='utf-8-sig'))
    organization = config['account']['casdoor_redis']['organization']
    subject = str(uuid.uuid5(uuid.NAMESPACE_URL, 'privchat-system:' + organization))
    name = 'privchat-system'
    display = '系统通知'
    with psycopg.connect(env['DATABASE_URL'], connect_timeout=10) as local:
        local.execute("SET LOCAL lock_timeout='10s'")
        local.execute("SET LOCAL statement_timeout='30s'")
        if not args.apply:
            local.execute('SET TRANSACTION READ ONLY')
        marker = local.execute("SELECT obj_description('public.\"user\"'::regclass)").fetchone()[0]
        if not marker or not marker.startswith('privchat split identity v1:'):
            raise ValueError('Expected the PrivChat split identity database')
        if args.apply:
            # Same lock as CasdoorDirectory::project; its outbox consumer cannot
            # allocate a normal ID while the reserved local identity is inserted.
            local.execute('SELECT pg_advisory_xact_lock(hashtextextended(%s,0))',
                          (f'casdoor:{organization}:{subject}',))
        rows = local.execute('SELECT user_id,owner,id,name,user_type,is_forbidden,is_deleted '
                             'FROM public."user" WHERE user_id=1 OR (owner=%s AND (id=%s OR name=%s))',
                             (organization, subject, name)).fetchall()
        expected = (1, organization, subject, name, 1, False, False)
        if rows and rows != [expected]:
            raise ValueError('Local reserved ID or system identity conflicts; no user was overwritten')
        with psycopg.connect(env['CASDOOR_DATABASE_URL'], connect_timeout=10) as remote:
            remote.execute("SET LOCAL lock_timeout='10s'")
            remote.execute("SET LOCAL statement_timeout='30s'")
            if not args.apply:
                remote.execute('SET TRANSACTION READ ONLY')
            candidates = remote.execute('SELECT owner,id,name,user_type,is_forbidden,is_deleted,is_admin '
                                        'FROM public."user" WHERE owner=%s AND (id=%s OR name=%s)',
                                        (organization, subject, name)).fetchall()
            expected_remote = (organization, subject, name, 1, False, False, False)
            if candidates and candidates != [expected_remote]:
                raise ValueError('Casdoor system identity conflicts; no account was overwritten')
            if not args.apply:
                print(f'Check: local_system_exists={bool(rows)}, casdoor_system_exists={bool(candidates)}')
                return
            if not candidates:
                # No usable credentials are distributed. A random password is
                # discarded; the local user_type=1 also denies interactive IM login.
                remote.execute('INSERT INTO public."user" '
                               '(owner,id,name,display_name,user_type,is_forbidden,is_deleted,is_admin,password,password_type) '
                               'VALUES (%s,%s,%s,%s,1,false,false,false,%s,%s)',
                               (organization, subject, name, display, secrets.token_urlsafe(64), 'plain'))
            if not rows:
                local.execute('INSERT INTO public."user" '
                              '(user_id,owner,id,name,display_name,user_type,is_forbidden,is_deleted) '
                              'VALUES (1,%s,%s,%s,%s,1,false,false)',
                              (organization, subject, name, display))
            # Remote commits first. A retry verifies the already-created record
            # if the local commit fails; credentials/profiles are never reset.
        actual = local.execute('SELECT user_id,owner,id,name,user_type,is_forbidden,is_deleted '
                               'FROM public."user" WHERE user_id=1').fetchone()
        if actual != expected:
            raise ValueError('System identity verification failed')
    print('OK: system identity committed and verified (user_id=1, user_type=1, name=privchat-system)')


if __name__ == '__main__':
    try:
        main()
    except psycopg.Error as error:
        # Database errors may contain credentials or sensitive row values.
        print(f'Database operation failed ({type(error).__name__}, SQLSTATE={error.sqlstate}); transaction rolled back.', file=sys.stderr)
        sys.exit(1)
    except (ValueError, KeyError) as error:
        print(str(error), file=sys.stderr)
        sys.exit(1)
