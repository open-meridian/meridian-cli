create role meridian_migrate login password 'm';
create role meridian_app login password 'a';
create role meridian_bor login password 'a' in role meridian_app;
create role meridian_lake login password 'a' in role meridian_app;
create role meridian_dashboard login password 'a' in role meridian_app;
create database meridian owner postgres;
\connect meridian
grant create, usage on schema public to meridian_migrate;
revoke create on schema public from meridian_app, public;
set role meridian_migrate;
alter default privileges in schema public grant select, insert, update, delete on tables to meridian_app;
create table lake_rows (id bigint primary key, v text);
insert into lake_rows values (1, 'a'), (2, 'b');
create table ownership_change (epoch bigint primary key, why text);
insert into ownership_change values (2, 'seat:book/0');
create sequence ownership_epoch;
create function ownership_generation_read() returns bigint language sql security definer
  set search_path = public, pg_temp as $$ select coalesce(max(epoch), 0) from ownership_change $$;
revoke all on function ownership_generation_read() from public;
create function lake_make_range(text) returns void language sql security definer
  set search_path = public, pg_temp as $$ select null::void $$;
revoke all on function lake_make_range(text) from public;
-- What core's migrate does after: grant_all_but_the_record, narrow_the_record.
grant select, insert, update, delete on table lake_rows to meridian_app;
grant execute on function lake_make_range(text) to meridian_app;
revoke all on table ownership_change from meridian_app;
revoke all on sequence ownership_epoch from meridian_app;
revoke all on function ownership_generation_read() from meridian_app;
grant execute on function ownership_generation_read() to meridian_bor;
grant execute on function ownership_generation_read() to meridian_lake;
reset role;
