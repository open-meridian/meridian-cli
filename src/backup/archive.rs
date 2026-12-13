//! The roles a backup's dump names in its privileges, read from the dump's
//! own table of contents, so restore can make each before `pg_restore`
//! grants to it.
//!
//! The dump is `pg_dump --format=custom` (meridian-core's
//! deploy/chart/files/backup.sh). Its table of contents is read as
//! PostgreSQL's pg_backup_archiver.c reads it (`ReadHead`, `ReadToc`;
//! pg_backup_custom.c's `_ReadExtraToc`), archive versions 1.12 to 1.16:
//! pg_dump 9.0 to 18. Each privilege entry (`ACL`, `DEFAULT ACL`) holds the
//! statements restore runs: `GRANT ... TO <role>`, `REVOKE ... FROM <role>`,
//! `SET SESSION AUTHORIZATION <role>` for a grantor not the owner, and
//! `ALTER DEFAULT PRIVILEGES FOR ROLE <role> ...`. No role list of the
//! deployment's is held here: whatever the dump names is what is read.

use std::collections::BTreeSet;

/// The archive versions read: 1.12 (pg_dump 9.0) to 1.16 (pg_dump 17 and 18).
const OLDEST: (u8, u8) = (1, 12);
const NEWEST: (u8, u8) = (1, 16);
/// pg_backup.h's `archCustom`.
const CUSTOM: u8 = 1;

/// Every role the dump's privilege entries name, PUBLIC aside, as written
/// (a quoted name unquoted).
pub fn granted_roles(dump: &[u8]) -> Result<BTreeSet<String>, String> {
    let mut named = BTreeSet::new();
    for (desc, defn) in privilege_entries(dump)? {
        if desc.contains("ACL") {
            for line in defn.lines() {
                roles_in(line, &mut named);
            }
        }
    }
    Ok(named)
}

/// Each table-of-contents entry's kind and statements, in the dump's order.
fn privilege_entries(dump: &[u8]) -> Result<Vec<(String, String)>, String> {
    let mut at = Reader {
        bytes: dump,
        at: 0,
        int_size: 0,
        version: (0, 0),
    };
    if at.take(5)? != b"PGDMP" {
        return Err("the backup's dump is not a pg_dump custom-format archive".into());
    }
    let (major, minor) = (at.byte()?, at.byte()?);
    at.byte()?; // the revision
    at.version = (major, minor);
    if at.version < OLDEST || at.version > NEWEST {
        return Err(format!(
            "the backup's dump is archive version {major}.{minor}, which restore does not read \
             (it reads {}.{} to {}.{})",
            OLDEST.0, OLDEST.1, NEWEST.0, NEWEST.1
        ));
    }
    at.int_size = usize::from(at.byte()?);
    if !(1..=8).contains(&at.int_size) {
        return Err(format!(
            "the backup's dump says its integers are {} bytes",
            at.int_size
        ));
    }
    let offset_size = usize::from(at.byte()?);
    if at.byte()? != CUSTOM {
        return Err("the backup's dump is not a pg_dump custom-format archive".into());
    }
    if at.version >= (1, 15) {
        at.byte()?; // the compression algorithm
    } else {
        at.int()?; // the compression level
    }
    for _ in 0..7 {
        at.int()?; // the time it was made
    }
    for _ in 0..3 {
        at.text()?; // the database's name, the server's and pg_dump's versions
    }
    let count = at.int()?;
    let mut entries = Vec::new();
    for _ in 0..count.max(0) {
        at.int()?; // the dump ID
        at.int()?; // whether it had a dumper
        at.text()?; // the catalog's table OID
        at.text()?; // the OID
        at.text()?; // the tag
        let desc = at.text()?.unwrap_or_default();
        at.int()?; // the section
        let defn = at.text()?.unwrap_or_default();
        for _ in 0..4 {
            at.text()?; // its drop and copy statements, namespace and tablespace
        }
        if at.version >= (1, 14) {
            at.text()?; // the table access method
        }
        if at.version >= (1, 16) {
            at.int()?; // the relation's kind
        }
        at.text()?; // the owner
        at.text()?; // with OIDs
        while at.text()?.is_some() {} // its dependencies, to a null
        at.byte()?; // the data's offset: its flag, then its bytes
        at.take(offset_size)?;
        entries.push((desc, defn));
    }
    Ok(entries)
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    int_size: usize,
    version: (u8, u8),
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self
            .at
            .checked_add(n)
            .filter(|end| *end <= self.bytes.len());
        let Some(end) = end else {
            return Err(format!(
                "the backup's dump ends inside its table of contents, at byte {}",
                self.at
            ));
        };
        let taken = &self.bytes[self.at..end];
        self.at = end;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, String> {
        Ok(self.take(1)?[0])
    }

    /// pg_dump's `WriteInt`: a sign byte, then the magnitude, least
    /// significant byte first.
    fn int(&mut self) -> Result<i64, String> {
        let negative = self.byte()? != 0;
        let magnitude = self
            .take(self.int_size)?
            .iter()
            .rev()
            .fold(0i64, |sum, byte| (sum << 8) | i64::from(*byte));
        Ok(if negative { -magnitude } else { magnitude })
    }

    /// pg_dump's `WriteStr`: its length, then its bytes; -1 for none.
    fn text(&mut self) -> Result<Option<String>, String> {
        let length = self.int()?;
        if length < 0 {
            return Ok(None);
        }
        let length =
            usize::try_from(length).map_err(|_| "a length past this machine's".to_string())?;
        Ok(Some(
            String::from_utf8_lossy(self.take(length)?).into_owned(),
        ))
    }
}

/// The roles one of pg_dump's privilege statements names.
fn roles_in(line: &str, named: &mut BTreeSet<String>) {
    let statement = line.trim().trim_end_matches(';');
    if let Some(grantor) = statement.strip_prefix("SET SESSION AUTHORIZATION ") {
        named.extend(leading(grantor));
        return;
    }
    if let Some((_, rest)) = statement.split_once("ALTER DEFAULT PRIVILEGES FOR ROLE ") {
        named.extend(leading(rest));
    }
    let statement = statement
        .strip_suffix(" WITH GRANT OPTION")
        .unwrap_or(statement);
    if !(statement.contains("GRANT ") || statement.contains("REVOKE ")) {
        return;
    }
    let Some((before, grantee)) = trailing(statement) else {
        return;
    };
    let quoted = grantee.starts_with('"');
    if (before.ends_with(" TO") || before.ends_with(" FROM")) && (quoted || grantee != "PUBLIC") {
        named.extend(unquoted(grantee));
    }
}

/// The identifier `said` starts with.
fn leading(said: &str) -> Option<String> {
    if said.starts_with('"') {
        let mut end = 1;
        let bytes = said.as_bytes();
        while end < bytes.len() {
            if bytes[end] == b'"' {
                if bytes.get(end + 1) == Some(&b'"') {
                    end += 2;
                    continue;
                }
                return unquoted(&said[..=end]);
            }
            end += 1;
        }
        None
    } else {
        said.split(' ').next().and_then(unquoted)
    }
}

/// The statement before its last identifier, and that identifier.
fn trailing(statement: &str) -> Option<(&str, &str)> {
    if statement.ends_with('"') {
        let bytes = statement.as_bytes();
        let mut start = statement.len() - 1;
        loop {
            let open = statement[..start].rfind('"')?;
            if open > 0 && bytes[open - 1] == b'"' {
                start = open - 1;
                continue;
            }
            return Some((statement[..open].trim_end(), &statement[open..]));
        }
    }
    statement.rsplit_once(' ')
}

/// An identifier as pg_dump's `fmtId` wrote it, unquoted.
fn unquoted(said: &str) -> Option<String> {
    let name = match said.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        Some(inner) => inner.replace("\"\"", "\""),
        None => said.to_string(),
    };
    (!name.is_empty()).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// fixtures/record-grants.dump: pg_dump 16 (archive 1.15) of the
    /// database fixtures/record-grants.sql makes, the ownership record's
    /// function granted to two seat holders' logins as meridian-core's
    /// migrate grants it.
    const DUMP: &[u8] = include_bytes!("fixtures/record-grants.dump");

    #[test]
    fn the_roles_a_dumps_grants_name_are_read_from_its_table_of_contents() {
        assert_eq!(
            granted_roles(DUMP).unwrap(),
            BTreeSet::from([
                "meridian_app".to_string(),
                "meridian_bor".to_string(),
                "meridian_lake".to_string(),
                "meridian_migrate".to_string(),
            ])
        );
    }

    #[test]
    fn a_statement_names_its_grantee_its_grantor_and_its_default_privileges_role() {
        let mut named = BTreeSet::new();
        for line in [
            "REVOKE ALL ON FUNCTION public.ownership_generation_read() FROM PUBLIC;",
            "GRANT ALL ON FUNCTION public.ownership_generation_read() TO meridian_bor;",
            "GRANT SELECT(v) ON TABLE public.\"to x\" TO \"Odd \"\"One\"\"\" WITH GRANT OPTION;",
            "SET SESSION AUTHORIZATION meridian_grantor;",
            "ALTER DEFAULT PRIVILEGES FOR ROLE meridian_migrate IN SCHEMA public GRANT SELECT ON TABLES TO meridian_app;",
            "RESET SESSION AUTHORIZATION;",
            "GRANT USAGE ON SCHEMA public TO \"PUBLIC\";",
        ] {
            roles_in(line, &mut named);
        }
        assert_eq!(
            named,
            BTreeSet::from([
                "Odd \"One\"".to_string(),
                "PUBLIC".to_string(),
                "meridian_app".to_string(),
                "meridian_bor".to_string(),
                "meridian_grantor".to_string(),
                "meridian_migrate".to_string(),
            ])
        );
    }

    #[test]
    fn a_dump_that_is_not_a_custom_archive_or_is_cut_short_is_refused() {
        assert!(granted_roles(b"-- plain SQL\n")
            .unwrap_err()
            .contains("not a pg_dump custom-format archive"));
        assert!(granted_roles(&DUMP[..200])
            .unwrap_err()
            .contains("ends inside its table of contents"));
        let mut newer = DUMP.to_vec();
        newer[6] = 17;
        assert!(granted_roles(&newer)
            .unwrap_err()
            .contains("archive version 1.17"));
    }
}
