use anyhow::{Context, Result, ensure};
use hickory_resolver::{
    Name, TokioResolver,
    config::{NameServerConfigGroup, ResolveHosts, ResolverConfig},
    name_server::TokioConnectionProvider,
};
use std::net::{Ipv4Addr, SocketAddr};

pub struct DnsProbe {
    resolver: TokioResolver,
    name: Name,
    expected_ipv4: Option<Ipv4Addr>,
}

impl DnsProbe {
    pub fn new(
        name: &str,
        resolver: Option<SocketAddr>,
        expected_ipv4: Option<Ipv4Addr>,
    ) -> Result<Self> {
        let mut name = Name::from_ascii(name).map_err(|_| anyhow::anyhow!("invalid DNS name"))?;
        ensure!(name.num_labels() > 0, "DNS name must not be the root label");
        name.set_fqdn(true);

        let mut builder = match resolver {
            Some(address) => {
                ensure!(
                    address.port() != 0 && !address.ip().is_unspecified(),
                    "invalid DNS resolver address"
                );
                let servers =
                    NameServerConfigGroup::from_ips_clear(&[address.ip()], address.port(), true);
                TokioResolver::builder_with_config(
                    ResolverConfig::from_parts(None, vec![], servers),
                    TokioConnectionProvider::default(),
                )
            }
            None => {
                TokioResolver::builder_tokio().context("load system DNS resolver configuration")?
            }
        };
        // Measure a query every time, not a local hosts entry or an in-process cache hit.
        let options = builder.options_mut();
        options.cache_size = 0;
        options.use_hosts_file = ResolveHosts::Never;
        Ok(Self {
            resolver: builder.build(),
            name,
            expected_ipv4,
        })
    }

    pub async fn check(&self) -> Result<(), &'static str> {
        let answer = self
            .resolver
            .ipv4_lookup(self.name.clone())
            .await
            .map_err(|error| {
                if error.is_nx_domain() {
                    "DNS name does not exist (NXDOMAIN)."
                } else if error.is_no_records_found() {
                    "DNS returned no IPv4 records."
                } else {
                    "DNS resolver did not return a usable answer."
                }
            })?;
        if let Some(expected) = self.expected_ipv4 {
            if !answer.iter().any(|record| record.0 == expected) {
                return Err("DNS response did not contain the expected IPv4 address.");
            }
        } else if answer.iter().next().is_none() {
            return Err("DNS returned no IPv4 records.");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hickory_resolver::proto::{
        op::{Message, MessageType, ResponseCode},
        rr::{RData, Record, rdata::A},
    };
    use tokio::net::UdpSocket;

    #[tokio::test]
    async fn queries_resolver_each_time_and_checks_answers() {
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let address = socket.local_addr().unwrap();
        let ipv4 = Ipv4Addr::new(192, 0, 2, 1);
        let server = tokio::spawn(async move {
            for ip in [Some(ipv4), Some(Ipv4Addr::new(192, 0, 2, 2)), None] {
                let mut buf = [0; 512];
                let (size, client) = socket.recv_from(&mut buf).await.unwrap();
                let query = Message::from_vec(&buf[..size]).unwrap();
                let question = query.queries()[0].clone();
                let mut reply = Message::new();
                reply
                    .set_id(query.id())
                    .set_message_type(MessageType::Response)
                    .set_recursion_available(true)
                    .add_query(question.clone());
                if let Some(ip) = ip {
                    reply.add_answer(Record::from_rdata(
                        question.name().clone(),
                        600,
                        RData::A(A(ip)),
                    ));
                } else {
                    reply.set_response_code(ResponseCode::NXDomain);
                }
                socket
                    .send_to(&reply.to_vec().unwrap(), client)
                    .await
                    .unwrap();
            }
        });
        let probe = DnsProbe::new("example.com", Some(address), Some(ipv4)).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            assert_eq!(probe.check().await, Ok(()));
            assert_eq!(
                probe.check().await,
                Err("DNS response did not contain the expected IPv4 address.")
            );
            assert_eq!(
                probe.check().await,
                Err("DNS name does not exist (NXDOMAIN).")
            );
            server.await.unwrap();
        })
        .await
        .unwrap();
    }
}
