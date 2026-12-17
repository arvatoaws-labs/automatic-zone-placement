//! Subnet to availability zone mapping, loaded from the subnets JSON file.

use std::net::IpAddr;
use std::path::Path;

use ipnet::IpNet;
use serde::Deserialize;

/// One entry of the subnets file, e.g. the output of `aws ec2 describe-subnets`.
#[derive(Debug, Deserialize)]
struct SubnetEntry {
    #[serde(rename = "CIDRBlock")]
    cidr_block: String,
    #[serde(rename = "AvailabilityZone")]
    availability_zone: String,
    #[serde(rename = "AvailabilityZoneId")]
    availability_zone_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    pub name: String,
    pub id: String,
}

#[derive(Debug)]
pub struct Subnets {
    entries: Vec<(IpNet, Zone)>,
}

impl Subnets {
    /// Loads and validates the subnets file.
    pub fn load(path: &Path) -> Result<Self, String> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| format!("Failed to load subnet data from {}: {e}", path.display()))?;
        Self::parse(&content).map_err(|e| format!("Failed to load subnet data from {}: {e}", path.display()))
    }

    pub fn parse(content: &str) -> Result<Self, String> {
        let raw: Vec<SubnetEntry> = serde_json::from_str(content).map_err(|e| e.to_string())?;
        let mut entries = Vec::with_capacity(raw.len());
        for entry in raw {
            let net: IpNet = entry
                .cidr_block
                .parse()
                .map_err(|e| format!("invalid CIDRBlock {:?}: {e}", entry.cidr_block))?;
            // Same as Python's ipaddress.ip_network(): host bits must not be set.
            if net.trunc() != net {
                return Err(format!(
                    "invalid CIDRBlock {:?}: has host bits set",
                    entry.cidr_block
                ));
            }
            entries.push((
                net,
                Zone {
                    name: entry.availability_zone,
                    id: entry.availability_zone_id,
                },
            ));
        }
        Ok(Self { entries })
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns the zone of the first subnet (in file order) that contains the address.
    pub fn zone_for(&self, ip: IpAddr) -> Option<&Zone> {
        self.entries
            .iter()
            .find(|(net, _)| net.contains(&ip))
            .map(|(_, zone)| zone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = r#"[
        {"CIDRBlock":"192.168.0.0/19","AvailabilityZone":"eu-central-1b","AvailabilityZoneId":"euc1-az3"},
        {"CIDRBlock":"192.168.0.0/16","AvailabilityZone":"eu-central-1a","AvailabilityZoneId":"euc1-az2"},
        {"CIDRBlock":"2001:db8::/32","AvailabilityZone":"eu-central-1c","AvailabilityZoneId":"euc1-az1"}
    ]"#;

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn finds_zone_first_match_wins() {
        let subnets = Subnets::parse(DATA).unwrap();
        assert_eq!(subnets.len(), 3);
        assert_eq!(
            subnets.zone_for(ip("192.168.0.10")).unwrap().name,
            "eu-central-1b"
        );
        assert_eq!(
            subnets.zone_for(ip("192.168.200.1")).unwrap().name,
            "eu-central-1a"
        );
        assert_eq!(subnets.zone_for(ip("2001:db8::1")).unwrap().id, "euc1-az1");
        assert!(subnets.zone_for(ip("10.0.0.1")).is_none());
    }

    #[test]
    fn rejects_invalid_files() {
        assert!(Subnets::parse("not json").is_err());
        assert!(Subnets::parse(r#"[{"CIDRBlock":"10.0.0.0/8","AvailabilityZone":"a"}]"#).is_err());
        assert!(
            Subnets::parse(r#"[{"CIDRBlock":"nope","AvailabilityZone":"a","AvailabilityZoneId":"b"}]"#)
                .is_err()
        );
        assert!(
            Subnets::parse(r#"[{"CIDRBlock":"10.0.0.1/8","AvailabilityZone":"a","AvailabilityZoneId":"b"}]"#)
                .is_err()
        );
    }

    #[test]
    fn accepts_empty_list() {
        assert_eq!(Subnets::parse("[]").unwrap().len(), 0);
    }
}
