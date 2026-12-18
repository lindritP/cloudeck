//! VPC: the networks, their subnets, route tables and routes, gateways, endpoints, network ACLs and their rules,
//! network interfaces and peering connections. All of it is only read.

use aws_sdk_ec2::{
    Client,
    types::{
        Filter, InternetGateway, NatGateway, NetworkAcl, NetworkAclEntry, NetworkInterface, Route,
        RouteOrigin, RouteState, RouteTable, Subnet, Vpc, VpcAttributeName, VpcEndpoint,
        VpcPeeringConnection, VpcPeeringConnectionVpcInfo,
    },
};

use super::{
    ec2::{name_tag, state_tone, tags},
    pretty_json, when,
};
use crate::{
    backend::BackendError,
    errors::Errors,
    resource::{Cell, Details, Item, Kind, Page, Scope, Section, Tone},
};

type Result<T> = std::result::Result<T, BackendError>;

/// The rule number of the last rule of every network ACL, which denies what no other rule allowed.
const LAST_RULE: i32 = 32767;

pub async fn list(
    client: &Client,
    kind: Kind,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    match kind {
        Kind::Vpcs => vpcs(client, token, errors).await,
        Kind::Subnets => subnets(client, scope, token, errors).await,
        Kind::RouteTables => route_tables(client, scope, token, errors).await,
        Kind::Routes => routes(client, scope, errors).await,
        Kind::InternetGateways => internet_gateways(client, scope, token, errors).await,
        Kind::NatGateways => nat_gateways(client, scope, token, errors).await,
        Kind::VpcEndpoints => endpoints(client, scope, token, errors).await,
        Kind::NetworkAcls => network_acls(client, scope, token, errors).await,
        Kind::NetworkAclRules => acl_rules(client, scope, errors).await,
        Kind::NetworkInterfaces => network_interfaces(client, scope, token, errors).await,
        Kind::PeeringConnections => peering_connections(client, scope, token, errors).await,
        _ => Err(BackendError::Other(format!("{kind:?} is no VPC list"))),
    }
}

fn filter(name: &str, value: &str) -> Filter {
    Filter::builder().name(name).values(value).build()
}

/// The filter for what is in the VPC of `scope`; none for the whole region.
pub(super) fn in_vpc(scope: &Scope, name: &str) -> Option<Vec<Filter>> {
    match scope {
        Scope::Vpc(vpc) => Some(vec![filter(name, vpc)]),
        _ => None,
    }
}

fn yes_no(value: Option<bool>) -> &'static str {
    match value {
        Some(true) => "yes",
        Some(false) => "no",
        None => "",
    }
}

fn flag(value: bool) -> Cell {
    if value {
        Cell::text("yes")
    } else {
        Cell::muted("no")
    }
}

fn count(value: usize) -> Cell {
    Cell::number(value.to_string(), value as i64)
}

/// The name of a resource: its Name tag, else its ID.
fn named<'a>(name: &'a str, id: &'a str) -> &'a str {
    if name.is_empty() { id } else { name }
}

async fn vpcs(client: &Client, token: Option<String>, errors: &Errors) -> Result<Page> {
    let output = client
        .describe_vpcs()
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: output.vpcs().iter().map(vpc_item).collect(),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

pub(crate) fn vpc_item(vpc: &Vpc) -> Item {
    let id = vpc.vpc_id().unwrap_or_default();
    let name = name_tag(vpc.tags()).unwrap_or_default();
    let state = vpc.state().map(|state| state.as_str()).unwrap_or_default();
    Item::new(
        id,
        named(name, id),
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::text(vpc.cidr_block().unwrap_or_default()),
            Cell::text(state).tone(state_tone(state)),
            flag(vpc.is_default().unwrap_or_default()),
        ],
    )
    .opens(Kind::Subnets, Scope::Vpc(id.to_owned()))
}

/// Every route table, of one VPC with `filters`: a subnet's type depends on a table that may be on any page.
async fn all_route_tables(
    client: &Client,
    filters: Option<Vec<Filter>>,
) -> Option<Vec<RouteTable>> {
    client
        .describe_route_tables()
        .set_filters(filters)
        .into_paginator()
        .items()
        .send()
        .try_collect()
        .await
        .ok()
}

async fn subnets(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let (output, tables) = tokio::join!(
        client
            .describe_subnets()
            .set_filters(in_vpc(scope, "vpc-id"))
            .max_results(1000)
            .set_next_token(token)
            .send(),
        all_route_tables(client, in_vpc(scope, "vpc-id")),
    );
    let output = output.map_err(|error| errors.sdk(error))?;
    // without the route tables (not allowed to read them, say) the subnets still show, only without their type
    let tables = tables.unwrap_or_default();
    Ok(Page {
        items: output
            .subnets()
            .iter()
            .map(|subnet| subnet_item(subnet, &tables))
            .collect(),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

pub(crate) fn subnet_item(subnet: &Subnet, tables: &[RouteTable]) -> Item {
    let id = subnet.subnet_id().unwrap_or_default();
    let name = name_tag(subnet.tags()).unwrap_or_default();
    let vpc = subnet.vpc_id().unwrap_or_default();
    let free = i64::from(subnet.available_ip_address_count().unwrap_or_default());
    let exposure = table_of(id, vpc, tables).map(exposure).unwrap_or_default();
    Item::new(
        id,
        named(name, id),
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::text(exposure).tone(match exposure {
                "public" => Tone::Accent,
                "isolated" => Tone::Muted,
                _ => Tone::Normal,
            }),
            Cell::text(subnet.cidr_block().unwrap_or_default()),
            Cell::muted(subnet.availability_zone().unwrap_or_default()),
            Cell::number(free.to_string(), free),
            Cell::muted(vpc),
        ],
    )
    .opens(Kind::NetworkInterfaces, Scope::Subnet(id.to_owned()))
}

/// The route table a subnet uses: the one associated with it, else the main one of its VPC.
fn table_of<'a>(subnet: &str, vpc: &str, tables: &'a [RouteTable]) -> Option<&'a RouteTable> {
    let associated = |table: &&RouteTable| {
        table
            .associations()
            .iter()
            .any(|association| association.subnet_id() == Some(subnet))
    };
    let main = |table: &&RouteTable| {
        table.vpc_id() == Some(vpc)
            && table
                .associations()
                .iter()
                .any(|association| association.main() == Some(true))
    };
    tables
        .iter()
        .find(associated)
        .or_else(|| tables.iter().find(main))
}

fn to_internet_gateway(route: &Route) -> bool {
    route.gateway_id().is_some_and(|id| id.starts_with("igw-"))
}

/// The route that takes what no other route takes: the one to an internet gateway, if IPv4 and IPv6 differ.
fn default_route(table: &RouteTable) -> Option<&Route> {
    let defaults = || {
        table.routes().iter().filter(|route| {
            route.state() != Some(&RouteState::Blackhole)
                && (route.destination_cidr_block() == Some("0.0.0.0/0")
                    || route.destination_ipv6_cidr_block() == Some("::/0"))
        })
    };
    defaults()
        .find(|route| to_internet_gateway(route))
        .or_else(|| defaults().next())
}

/// What a subnet with this route table is: `public` if its default route goes to an internet gateway, `private` if
/// it goes elsewhere (a NAT gateway, a transit gateway, …), `isolated` if there is none.
fn exposure(table: &RouteTable) -> &'static str {
    match default_route(table) {
        Some(route) if to_internet_gateway(route) => "public",
        Some(_) => "private",
        None => "isolated",
    }
}

async fn route_tables(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let output = client
        .describe_route_tables()
        .set_filters(in_vpc(scope, "vpc-id"))
        .max_results(100)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: output.route_tables().iter().map(route_table_item).collect(),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

fn is_main(table: &RouteTable) -> bool {
    table
        .associations()
        .iter()
        .any(|association| association.main() == Some(true))
}

fn subnets_of(table: &RouteTable) -> Vec<&str> {
    table
        .associations()
        .iter()
        .filter_map(|association| association.subnet_id())
        .collect()
}

pub(crate) fn route_table_item(table: &RouteTable) -> Item {
    let id = table.route_table_id().unwrap_or_default();
    let name = name_tag(table.tags()).unwrap_or_default();
    Item::new(
        id,
        named(name, id),
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::muted(table.vpc_id().unwrap_or_default()),
            flag(is_main(table)),
            count(subnets_of(table).len()),
            count(table.routes().len()),
        ],
    )
    .opens(Kind::Routes, Scope::RouteTable(id.to_owned()))
}

async fn one_route_table(client: &Client, id: &str, errors: &Errors) -> Result<RouteTable> {
    client
        .describe_route_tables()
        .route_table_ids(id)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?
        .route_tables()
        .first()
        .cloned()
        .ok_or_else(|| BackendError::Other(format!("route table {id} not found")))
}

async fn routes(client: &Client, scope: &Scope, errors: &Errors) -> Result<Page> {
    let Scope::RouteTable(table) = scope else {
        return Err(BackendError::Other("routes belong to a route table".into()));
    };
    let table = one_route_table(client, table, errors).await?;
    Ok(Page {
        items: table.routes().iter().map(route_item).collect(),
        next: None,
    })
}

fn destination(route: &Route) -> &str {
    route
        .destination_cidr_block()
        .or(route.destination_ipv6_cidr_block())
        .or(route.destination_prefix_list_id())
        .unwrap_or_default()
}

/// Where a route sends its traffic: `local`, a gateway, a peering connection, a network interface, …
fn target(route: &Route) -> String {
    let target = route
        .gateway_id()
        .or(route.nat_gateway_id())
        .or(route.transit_gateway_id())
        .or(route.vpc_peering_connection_id())
        .or(route.egress_only_internet_gateway_id())
        .or(route.local_gateway_id())
        .or(route.carrier_gateway_id())
        .or(route.network_interface_id())
        .or(route.instance_id())
        .or(route.core_network_arn())
        .or(route.odb_network_arn())
        .unwrap_or_default();
    // a NAT instance is known by its interface and by itself
    match (route.network_interface_id(), route.instance_id()) {
        (Some(interface), Some(instance)) if target == interface => {
            format!("{interface} ({instance})")
        }
        _ => target.to_owned(),
    }
}

pub(crate) fn route_item(route: &Route) -> Item {
    let destination = destination(route);
    let target = target(route);
    let state = route
        .state()
        .map(|state| state.as_str())
        .unwrap_or_default();
    let propagated = route.origin() == Some(&RouteOrigin::EnableVgwRoutePropagation);
    Item::new(
        destination,
        format!("{destination} → {target}"),
        vec![
            Cell::text(destination),
            Cell::text(&target).tone(if target == "local" {
                Tone::Muted
            } else {
                Tone::Normal
            }),
            Cell::text(state).tone(match state {
                "active" => Tone::Good,
                "blackhole" => Tone::Bad,
                _ => Tone::Warn,
            }),
            flag(propagated),
        ],
    )
    .state(state)
}

async fn internet_gateways(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let output = client
        .describe_internet_gateways()
        .set_filters(in_vpc(scope, "attachment.vpc-id"))
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: output
            .internet_gateways()
            .iter()
            .map(internet_gateway_item)
            .collect(),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

/// `attached`, `detached`, or on its way: AWS calls an attached gateway `available`.
fn attachment(gateway: &InternetGateway) -> &str {
    match gateway
        .attachments()
        .first()
        .and_then(|attachment| attachment.state())
        .map(|state| state.as_str())
    {
        Some("available" | "attached") => "attached",
        Some(other) => other,
        None => "detached",
    }
}

pub(crate) fn internet_gateway_item(gateway: &InternetGateway) -> Item {
    let id = gateway.internet_gateway_id().unwrap_or_default();
    let name = name_tag(gateway.tags()).unwrap_or_default();
    let state = attachment(gateway);
    Item::new(
        id,
        named(name, id),
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::text(state).tone(state_tone(state)),
            Cell::muted(
                gateway
                    .attachments()
                    .first()
                    .and_then(|attachment| attachment.vpc_id())
                    .unwrap_or_default(),
            ),
        ],
    )
    .state(state)
}

async fn nat_gateways(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let output = client
        .describe_nat_gateways()
        .set_filter(in_vpc(scope, "vpc-id"))
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: output.nat_gateways().iter().map(nat_gateway_item).collect(),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

pub(crate) fn nat_gateway_item(gateway: &NatGateway) -> Item {
    let id = gateway.nat_gateway_id().unwrap_or_default();
    let name = name_tag(gateway.tags()).unwrap_or_default();
    let state = gateway
        .state()
        .map(|state| state.as_str())
        .unwrap_or_default();
    let addresses = gateway.nat_gateway_addresses();
    let primary = addresses
        .iter()
        .find(|address| address.is_primary() == Some(true))
        .or(addresses.first());
    Item::new(
        id,
        named(name, id),
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::text(state).tone(state_tone(state)),
            Cell::text(
                gateway
                    .connectivity_type()
                    .map(|connectivity| connectivity.as_str())
                    .unwrap_or_default(),
            ),
            Cell::text(
                primary
                    .and_then(|address| address.public_ip())
                    .unwrap_or_default(),
            ),
            Cell::muted(gateway.subnet_id().unwrap_or_default()),
            Cell::muted(gateway.vpc_id().unwrap_or_default()),
        ],
    )
    .state(state)
}

async fn endpoints(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let output = client
        .describe_vpc_endpoints()
        .set_filters(in_vpc(scope, "vpc-id"))
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: output.vpc_endpoints().iter().map(endpoint_item).collect(),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

/// `s3` of `com.amazonaws.eu-central-1.s3`: the service of an endpoint without what all those of AWS in one
/// region start with. The services of others keep their whole name.
fn short_service(name: &str) -> &str {
    let is_region =
        |part: &str| part.matches('-').count() >= 2 && part.ends_with(|c: char| c.is_ascii_digit());
    match name
        .strip_prefix("com.amazonaws.")
        .and_then(|rest| rest.split_once('.'))
    {
        Some((region, service)) if is_region(region) => service,
        _ => name,
    }
}

/// The state of an endpoint as the API writes it, `available` or `pendingAcceptance`: the SDK knows the states
/// with a capital letter, which the API does not send.
fn endpoint_state(endpoint: &VpcEndpoint) -> String {
    let state = endpoint
        .state()
        .map(|state| state.as_str())
        .unwrap_or_default();
    let mut chars = state.chars();
    chars
        .next()
        .map(|first| first.to_lowercase().chain(chars).collect())
        .unwrap_or_default()
}

pub(crate) fn endpoint_item(endpoint: &VpcEndpoint) -> Item {
    let id = endpoint.vpc_endpoint_id().unwrap_or_default();
    let name = name_tag(endpoint.tags()).unwrap_or_default();
    let state = endpoint_state(endpoint);
    Item::new(
        id,
        named(name, id),
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::text(short_service(endpoint.service_name().unwrap_or_default())),
            Cell::text(
                endpoint
                    .vpc_endpoint_type()
                    .map(|kind| kind.as_str())
                    .unwrap_or_default(),
            ),
            Cell::text(&state).tone(state_tone(&state.to_lowercase())),
            Cell::muted(endpoint.vpc_id().unwrap_or_default()),
        ],
    )
    .state(state)
}

async fn network_acls(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let output = client
        .describe_network_acls()
        .set_filters(in_vpc(scope, "vpc-id"))
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: output.network_acls().iter().map(network_acl_item).collect(),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

pub(crate) fn network_acl_item(acl: &NetworkAcl) -> Item {
    let id = acl.network_acl_id().unwrap_or_default();
    let name = name_tag(acl.tags()).unwrap_or_default();
    Item::new(
        id,
        named(name, id),
        vec![
            Cell::text(name),
            Cell::muted(id),
            Cell::muted(acl.vpc_id().unwrap_or_default()),
            flag(acl.is_default().unwrap_or_default()),
            count(acl.associations().len()),
        ],
    )
    .opens(Kind::NetworkAclRules, Scope::NetworkAcl(id.to_owned()))
}

async fn one_network_acl(client: &Client, id: &str, errors: &Errors) -> Result<NetworkAcl> {
    client
        .describe_network_acls()
        .network_acl_ids(id)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?
        .network_acls()
        .first()
        .cloned()
        .ok_or_else(|| BackendError::Other(format!("network ACL {id} not found")))
}

async fn acl_rules(client: &Client, scope: &Scope, errors: &Errors) -> Result<Page> {
    let Scope::NetworkAcl(acl) = scope else {
        return Err(BackendError::Other("rules belong to a network ACL".into()));
    };
    let acl = one_network_acl(client, acl, errors).await?;
    Ok(Page {
        items: in_order(acl.entries())
            .into_iter()
            .map(acl_rule_item)
            .collect(),
        next: None,
    })
}

/// Inbound before outbound, each in the order the rules are tried.
pub(crate) fn in_order(entries: &[NetworkAclEntry]) -> Vec<&NetworkAclEntry> {
    let mut entries: Vec<&NetworkAclEntry> = entries.iter().collect();
    entries.sort_by_key(|entry| {
        (
            entry.egress().unwrap_or_default(),
            entry.rule_number().unwrap_or_default(),
        )
    });
    entries
}

/// A protocol by its name; network ACLs know them by number.
fn protocol(number: &str) -> &str {
    match number {
        "-1" => "all",
        "1" => "icmp",
        "6" => "tcp",
        "17" => "udp",
        "58" => "icmpv6",
        other => other,
    }
}

/// The ports of a rule, or for ICMP its type and code.
fn ports(entry: &NetworkAclEntry) -> String {
    let any = |number: Option<i32>| match number {
        Some(-1) | None => "all".to_owned(),
        Some(number) => number.to_string(),
    };
    match (entry.port_range(), entry.icmp_type_code()) {
        (Some(range), _) => match (range.from(), range.to()) {
            (Some(0), Some(65535)) => "all".into(),
            (Some(from), Some(to)) if from == to => from.to_string(),
            (Some(from), Some(to)) => format!("{from}-{to}"),
            (Some(port), None) | (None, Some(port)) => port.to_string(),
            (None, None) => "all".into(),
        },
        (None, Some(icmp)) => match (any(icmp.r#type()), any(icmp.code())) {
            (kind, code) if kind == "all" && code == "all" => "all".into(),
            (kind, code) if code == "all" => format!("type {kind}"),
            (kind, code) => format!("type {kind}/{code}"),
        },
        (None, None) => "all".into(),
    }
}

pub(crate) fn acl_rule_item(entry: &NetworkAclEntry) -> Item {
    let egress = entry.egress().unwrap_or_default();
    let number = entry.rule_number().unwrap_or_default();
    let shown = if number == LAST_RULE {
        "*".to_owned()
    } else {
        number.to_string()
    };
    let protocol = protocol(entry.protocol().unwrap_or_default());
    let ports = ports(entry);
    let peer = entry
        .cidr_block()
        .or(entry.ipv6_cidr_block())
        .unwrap_or_default();
    let action = entry
        .rule_action()
        .map(|action| action.as_str())
        .unwrap_or_default();
    let direction = if egress { "out" } else { "in" };
    Item::new(
        format!("{direction} {number}"),
        format!("{direction} {shown} {protocol} {ports} {peer} {action}"),
        vec![
            Cell::text(if egress { "outbound" } else { "inbound" }),
            Cell::number(shown, i64::from(number)),
            Cell::text(protocol),
            Cell::text(&ports),
            Cell::text(peer),
            Cell::text(action).tone(match action {
                "allow" => Tone::Good,
                _ => Tone::Bad,
            }),
        ],
    )
    .state(if egress { "egress" } else { "ingress" })
}

async fn network_interfaces(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let filters = match scope {
        Scope::Subnet(subnet) => Some(vec![filter("subnet-id", subnet)]),
        _ => in_vpc(scope, "vpc-id"),
    };
    let output = client
        .describe_network_interfaces()
        .set_filters(filters)
        .max_results(1000)
        .set_next_token(token)
        .send()
        .await
        .map_err(|error| errors.sdk(error))?;
    Ok(Page {
        items: output
            .network_interfaces()
            .iter()
            .map(network_interface_item)
            .collect(),
        next: output.next_token().map(ToOwned::to_owned),
    })
}

/// What a network interface is attached to: an instance, or the service that owns the attachment.
fn attached_to(interface: &NetworkInterface) -> &str {
    interface
        .attachment()
        .and_then(|attachment| attachment.instance_id().or(attachment.instance_owner_id()))
        .unwrap_or_default()
}

pub(crate) fn network_interface_item(interface: &NetworkInterface) -> Item {
    let id = interface.network_interface_id().unwrap_or_default();
    let name = name_tag(interface.tag_set()).unwrap_or_default();
    let description = match interface.description().unwrap_or_default() {
        "" => name,
        description => description,
    };
    let status = interface
        .status()
        .map(|status| status.as_str())
        .unwrap_or_default();
    Item::new(
        id,
        named(named(name, description), id),
        vec![
            Cell::text(description),
            Cell::text(interface.private_ip_address().unwrap_or_default()),
            Cell::text(attached_to(interface)),
            // one nothing is attached to is `available`: left over, or waiting
            Cell::text(status).tone(match status {
                "in-use" => Tone::Good,
                "available" => Tone::Muted,
                _ => Tone::Warn,
            }),
            Cell::muted(id),
            Cell::text(
                interface
                    .association()
                    .and_then(|association| association.public_ip())
                    .unwrap_or_default(),
            ),
            Cell::muted(
                interface
                    .interface_type()
                    .map(|kind| kind.as_str())
                    .unwrap_or_default(),
            ),
            Cell::muted(interface.subnet_id().unwrap_or_default()),
        ],
    )
    .state(status)
}

async fn peering_connections(
    client: &Client,
    scope: &Scope,
    token: Option<String>,
    errors: &Errors,
) -> Result<Page> {
    let request = |filters: Option<Vec<Filter>>| {
        client
            .describe_vpc_peering_connections()
            .set_filters(filters)
            .max_results(1000)
    };
    let Scope::Vpc(vpc) = scope else {
        let output = request(None)
            .set_next_token(token)
            .send()
            .await
            .map_err(|error| errors.sdk(error))?;
        return Ok(Page {
            items: output
                .vpc_peering_connections()
                .iter()
                .map(peering_item)
                .collect(),
            next: output.next_token().map(ToOwned::to_owned),
        });
    };
    // the VPC asked for the connection or accepted it; no filter says "either"
    let (requested, accepted) = tokio::join!(
        request(Some(vec![filter("requester-vpc-info.vpc-id", vpc)])).send(),
        request(Some(vec![filter("accepter-vpc-info.vpc-id", vpc)])).send(),
    );
    let requested = requested.map_err(|error| errors.sdk(error))?;
    let accepted = accepted.map_err(|error| errors.sdk(error))?;
    let mut items: Vec<Item> = Vec::new();
    for connection in requested
        .vpc_peering_connections()
        .iter()
        .chain(accepted.vpc_peering_connections())
    {
        let item = peering_item(connection);
        // a connection between two ranges of the same VPC is on both sides
        if items.iter().all(|other| other.id != item.id) {
            items.push(item);
        }
    }
    Ok(Page { items, next: None })
}

/// One side of a peering connection: the VPC and its address range.
fn side(info: Option<&VpcPeeringConnectionVpcInfo>) -> (&str, &str) {
    (
        info.and_then(|info| info.vpc_id()).unwrap_or_default(),
        info.and_then(|info| info.cidr_block()).unwrap_or_default(),
    )
}

pub(crate) fn peering_item(connection: &VpcPeeringConnection) -> Item {
    let id = connection.vpc_peering_connection_id().unwrap_or_default();
    let name = name_tag(connection.tags()).unwrap_or_default();
    let status = connection
        .status()
        .and_then(|status| status.code())
        .map(|code| code.as_str())
        .unwrap_or_default();
    let (requester, requester_range) = side(connection.requester_vpc_info());
    let (accepter, accepter_range) = side(connection.accepter_vpc_info());
    Item::new(
        id,
        named(name, id),
        vec![
            Cell::text(name),
            Cell::text(status).tone(state_tone(status)),
            Cell::text(requester),
            Cell::text(accepter),
            Cell::muted(id),
            Cell::muted(requester_range),
            Cell::muted(accepter_range),
        ],
    )
    .state(status)
}

fn missing(what: &str, id: &str) -> BackendError {
    BackendError::Other(format!("{what} {id} not found"))
}

fn joined<'a>(values: impl IntoIterator<Item = &'a str>) -> String {
    values.into_iter().collect::<Vec<_>>().join(", ")
}

pub async fn describe(
    client: &Client,
    kind: Kind,
    item: &Item,
    errors: &Errors,
) -> Result<Details> {
    let id = item.id.as_str();
    let sections = match kind {
        Kind::Vpcs => {
            let attribute = |name: VpcAttributeName| {
                client
                    .describe_vpc_attribute()
                    .vpc_id(id)
                    .attribute(name)
                    .send()
            };
            let (output, support, hostnames) = tokio::join!(
                client.describe_vpcs().vpc_ids(id).send(),
                attribute(VpcAttributeName::EnableDnsSupport),
                attribute(VpcAttributeName::EnableDnsHostnames),
            );
            let output = output.map_err(|error| errors.sdk(error))?;
            let vpc = output.vpcs().first().ok_or_else(|| missing("VPC", id))?;
            // the two DNS settings are asked one by one; the details show without them too
            let support = support
                .ok()
                .and_then(|output| output.enable_dns_support().and_then(|value| value.value()));
            let hostnames = hostnames.ok().and_then(|output| {
                output
                    .enable_dns_hostnames()
                    .and_then(|value| value.value())
            });
            vpc_details(vpc, support, hostnames)
        }
        Kind::Subnets => {
            let output = client
                .describe_subnets()
                .subnet_ids(id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let subnet = output
                .subnets()
                .first()
                .ok_or_else(|| missing("subnet", id))?;
            let vpc = subnet.vpc_id().unwrap_or_default();
            let tables = all_route_tables(client, Some(vec![filter("vpc-id", vpc)]))
                .await
                .unwrap_or_default();
            subnet_details(subnet, &tables)
        }
        Kind::RouteTables => route_table_details(&one_route_table(client, id, errors).await?),
        Kind::InternetGateways => {
            let output = client
                .describe_internet_gateways()
                .internet_gateway_ids(id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let gateway = output
                .internet_gateways()
                .first()
                .ok_or_else(|| missing("internet gateway", id))?;
            internet_gateway_details(gateway)
        }
        Kind::NatGateways => {
            let output = client
                .describe_nat_gateways()
                .nat_gateway_ids(id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let gateway = output
                .nat_gateways()
                .first()
                .ok_or_else(|| missing("NAT gateway", id))?;
            nat_gateway_details(gateway)
        }
        Kind::VpcEndpoints => {
            let output = client
                .describe_vpc_endpoints()
                .vpc_endpoint_ids(id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let endpoint = output
                .vpc_endpoints()
                .first()
                .ok_or_else(|| missing("endpoint", id))?;
            endpoint_details(endpoint)
        }
        Kind::NetworkAcls => network_acl_details(&one_network_acl(client, id, errors).await?),
        Kind::NetworkInterfaces => {
            let output = client
                .describe_network_interfaces()
                .network_interface_ids(id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let interface = output
                .network_interfaces()
                .first()
                .ok_or_else(|| missing("network interface", id))?;
            network_interface_details(interface)
        }
        Kind::PeeringConnections => {
            let output = client
                .describe_vpc_peering_connections()
                .vpc_peering_connection_ids(id)
                .send()
                .await
                .map_err(|error| errors.sdk(error))?;
            let connection = output
                .vpc_peering_connections()
                .first()
                .ok_or_else(|| missing("peering connection", id))?;
            peering_details(connection)
        }
        _ => return Err(BackendError::Other(format!("{kind:?} is no VPC kind"))),
    };
    Ok(Details { sections })
}

/// `name (id)` for each security group.
fn groups<'a>(groups: impl Iterator<Item = (Option<&'a str>, Option<&'a str>)>) -> String {
    groups
        .map(|(name, id)| format!("{} ({})", name.unwrap_or_default(), id.unwrap_or_default()))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The details of a VPC; whether it resolves DNS names and gives its instances some are settings of their own.
pub(crate) fn vpc_details(
    vpc: &Vpc,
    dns_resolution: Option<bool>,
    dns_hostnames: Option<bool>,
) -> Vec<Section> {
    let more_ranges = vpc
        .cidr_block_association_set()
        .iter()
        .filter_map(|association| association.cidr_block())
        .filter(|range| Some(*range) != vpc.cidr_block());
    vec![
        Section::new("VPC")
            .field_opt("ID", vpc.vpc_id())
            .field_opt("Name", name_tag(vpc.tags()))
            .field(
                "State",
                vpc.state().map(|state| state.as_str()).unwrap_or_default(),
            )
            .field_opt("CIDR", vpc.cidr_block())
            .field("More CIDRs", joined(more_ranges))
            .field(
                "IPv6 CIDRs",
                joined(
                    vpc.ipv6_cidr_block_association_set()
                        .iter()
                        .filter_map(|association| association.ipv6_cidr_block()),
                ),
            )
            .field("Default", yes_no(vpc.is_default()))
            .field(
                "Tenancy",
                vpc.instance_tenancy()
                    .map(|tenancy| tenancy.as_str())
                    .unwrap_or_default(),
            )
            .field("DNS resolution", yes_no(dns_resolution))
            .field("DNS hostnames", yes_no(dns_hostnames))
            .field_opt("DHCP options", vpc.dhcp_options_id())
            .field_opt("Owner", vpc.owner_id()),
        tags(vpc.tags()),
    ]
}

/// The details of a subnet, with what `tables`, the route tables of its VPC, say about where its traffic goes.
pub(crate) fn subnet_details(subnet: &Subnet, tables: &[RouteTable]) -> Vec<Section> {
    let id = subnet.subnet_id().unwrap_or_default();
    let vpc = subnet.vpc_id().unwrap_or_default();
    let mut routing = Section::new("Routing");
    if let Some(table) = table_of(id, vpc, tables) {
        let table_id = table.route_table_id().unwrap_or_default();
        routing = routing
            .field("Type", exposure(table))
            .field(
                "Route table",
                if subnets_of(table).contains(&id) {
                    table_id.to_owned()
                } else {
                    format!("{table_id} (the main one of the VPC)")
                },
            )
            .field(
                "Default route",
                default_route(table).map(target).unwrap_or_default(),
            );
    }
    vec![
        Section::new("Subnet")
            .field("ID", id)
            .field_opt("Name", name_tag(subnet.tags()))
            .field(
                "State",
                subnet
                    .state()
                    .map(|state| state.as_str())
                    .unwrap_or_default(),
            )
            .field("VPC", vpc)
            .field_opt("CIDR", subnet.cidr_block())
            .field(
                "IPv6 CIDRs",
                joined(
                    subnet
                        .ipv6_cidr_block_association_set()
                        .iter()
                        .filter_map(|association| association.ipv6_cidr_block()),
                ),
            )
            .field(
                "Zone",
                match (subnet.availability_zone(), subnet.availability_zone_id()) {
                    (Some(zone), Some(id)) => format!("{zone} ({id})"),
                    (zone, _) => zone.unwrap_or_default().to_owned(),
                },
            )
            .field_opt(
                "Free IPs",
                subnet
                    .available_ip_address_count()
                    .map(|count| count.to_string()),
            )
            .field(
                "Public IP on launch",
                yes_no(subnet.map_public_ip_on_launch()),
            )
            .field("Default for its zone", yes_no(subnet.default_for_az()))
            .field_opt("Owner", subnet.owner_id()),
        routing,
        tags(subnet.tags()),
    ]
}

pub(crate) fn route_table_details(table: &RouteTable) -> Vec<Section> {
    let mut routes = Section::new("Routes");
    routes.fields = table
        .routes()
        .iter()
        .map(|route| {
            let target = target(route);
            let value = match route.state() {
                Some(RouteState::Blackhole) => format!("{target} (blackhole)"),
                _ => target,
            };
            (destination(route).to_owned(), value)
        })
        .collect();
    vec![
        Section::new("Route table")
            .field_opt("ID", table.route_table_id())
            .field_opt("Name", name_tag(table.tags()))
            .field_opt("VPC", table.vpc_id())
            .field("Main", yes_no(Some(is_main(table))))
            .field("Subnets", joined(subnets_of(table)))
            .field(
                "Gateways",
                joined(
                    table
                        .associations()
                        .iter()
                        .filter_map(|association| association.gateway_id()),
                ),
            )
            .field(
                "Propagated from",
                joined(
                    table
                        .propagating_vgws()
                        .iter()
                        .filter_map(|gateway| gateway.gateway_id()),
                ),
            )
            .field_opt("Owner", table.owner_id()),
        routes,
        tags(table.tags()),
    ]
}

pub(crate) fn internet_gateway_details(gateway: &InternetGateway) -> Vec<Section> {
    vec![
        Section::new("Internet gateway")
            .field_opt("ID", gateway.internet_gateway_id())
            .field_opt("Name", name_tag(gateway.tags()))
            .field("State", attachment(gateway))
            .field(
                "VPC",
                joined(
                    gateway
                        .attachments()
                        .iter()
                        .filter_map(|attachment| attachment.vpc_id()),
                ),
            )
            .field_opt("Owner", gateway.owner_id()),
        tags(gateway.tags()),
    ]
}

pub(crate) fn nat_gateway_details(gateway: &NatGateway) -> Vec<Section> {
    let mut addresses = Section::new("Addresses");
    addresses.fields = gateway
        .nat_gateway_addresses()
        .iter()
        .map(|address| {
            // a private gateway has no public address to go by
            let (label, private) = match address.public_ip() {
                Some(public) => (public, address.private_ip()),
                None => (address.private_ip().unwrap_or_default(), None),
            };
            let value = [
                private,
                address.allocation_id(),
                address.network_interface_id(),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", ");
            (label.to_owned(), value)
        })
        .collect();
    vec![
        Section::new("NAT gateway")
            .field_opt("ID", gateway.nat_gateway_id())
            .field_opt("Name", name_tag(gateway.tags()))
            .field(
                "State",
                gateway
                    .state()
                    .map(|state| state.as_str())
                    .unwrap_or_default(),
            )
            .field_opt("Failure", gateway.failure_message())
            .field(
                "Type",
                gateway
                    .connectivity_type()
                    .map(|connectivity| connectivity.as_str())
                    .unwrap_or_default(),
            )
            .field_opt("Subnet", gateway.subnet_id())
            .field_opt("VPC", gateway.vpc_id())
            .field("Created", when(gateway.create_time())),
        addresses,
        tags(gateway.tags()),
    ]
}

pub(crate) fn endpoint_details(endpoint: &VpcEndpoint) -> Vec<Section> {
    let mut sections = vec![
        Section::new("Endpoint")
            .field_opt("ID", endpoint.vpc_endpoint_id())
            .field_opt("Name", name_tag(endpoint.tags()))
            .field_opt("Service", endpoint.service_name())
            .field(
                "Type",
                endpoint
                    .vpc_endpoint_type()
                    .map(|kind| kind.as_str())
                    .unwrap_or_default(),
            )
            .field("State", endpoint_state(endpoint))
            .field_opt(
                "Failure",
                endpoint
                    .failure_reason()
                    .or(endpoint.last_error().and_then(|error| error.message())),
            )
            .field_opt("VPC", endpoint.vpc_id())
            .field("Created", when(endpoint.creation_timestamp()))
            .field_opt("Owner", endpoint.owner_id()),
        Section::new("Network")
            .field(
                "Subnets",
                joined(endpoint.subnet_ids().iter().map(String::as_str)),
            )
            .field(
                "Route tables",
                joined(endpoint.route_table_ids().iter().map(String::as_str)),
            )
            .field(
                "Security groups",
                groups(
                    endpoint
                        .groups()
                        .iter()
                        .map(|group| (group.group_name(), group.group_id())),
                ),
            )
            .field(
                "Network interfaces",
                joined(endpoint.network_interface_ids().iter().map(String::as_str)),
            )
            .field("Private DNS", yes_no(endpoint.private_dns_enabled()))
            .field(
                "DNS names",
                joined(
                    endpoint
                        .dns_entries()
                        .iter()
                        .filter_map(|entry| entry.dns_name()),
                ),
            ),
    ];
    if let Some(policy) = endpoint.policy_document() {
        sections.push(Section::new("Policy").field("Document", pretty_json(policy)));
    }
    sections.push(tags(endpoint.tags()));
    sections
}

pub(crate) fn network_acl_details(acl: &NetworkAcl) -> Vec<Section> {
    // per direction, the rule number and what the rule says
    let rules = |title: &str, egress: bool| {
        let mut section = Section::new(title);
        section.fields = in_order(acl.entries())
            .into_iter()
            .filter(|entry| entry.egress().unwrap_or_default() == egress)
            .map(|entry| {
                let cells = acl_rule_item(entry).cells;
                let rule = cells[2..]
                    .iter()
                    .map(|cell| cell.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                (cells[1].text.clone(), rule)
            })
            .collect();
        section
    };
    vec![
        Section::new("Network ACL")
            .field_opt("ID", acl.network_acl_id())
            .field_opt("Name", name_tag(acl.tags()))
            .field_opt("VPC", acl.vpc_id())
            .field("Default", yes_no(acl.is_default()))
            .field(
                "Subnets",
                joined(
                    acl.associations()
                        .iter()
                        .filter_map(|association| association.subnet_id()),
                ),
            )
            .field_opt("Owner", acl.owner_id()),
        rules("Inbound rules", false),
        rules("Outbound rules", true),
        tags(acl.tags()),
    ]
}

pub(crate) fn network_interface_details(interface: &NetworkInterface) -> Vec<Section> {
    let attachment = interface.attachment();
    let association = interface.association();
    vec![
        Section::new("Network interface")
            .field_opt("ID", interface.network_interface_id())
            .field_opt("Name", name_tag(interface.tag_set()))
            .field_opt("Description", interface.description())
            .field(
                "Status",
                interface
                    .status()
                    .map(|status| status.as_str())
                    .unwrap_or_default(),
            )
            .field(
                "Type",
                interface
                    .interface_type()
                    .map(|kind| kind.as_str())
                    .unwrap_or_default(),
            )
            .field_opt("VPC", interface.vpc_id())
            .field_opt("Subnet", interface.subnet_id())
            .field_opt("Zone", interface.availability_zone())
            .field_opt("MAC address", interface.mac_address())
            .field("Managed by AWS", yes_no(interface.requester_managed()))
            .field(
                "Source/destination check",
                yes_no(interface.source_dest_check()),
            )
            .field_opt("Owner", interface.owner_id()),
        Section::new("Addresses")
            .field(
                "Private IPs",
                joined(
                    interface
                        .private_ip_addresses()
                        .iter()
                        .filter_map(|address| address.private_ip_address()),
                ),
            )
            .field_opt("Private DNS", interface.private_dns_name())
            .field_opt(
                "Public IP",
                association.and_then(|association| association.public_ip()),
            )
            .field_opt(
                "Public DNS",
                association.and_then(|association| association.public_dns_name()),
            )
            .field_opt(
                "Elastic IP",
                association.and_then(|association| association.allocation_id()),
            )
            .field(
                "IPv6",
                joined(
                    interface
                        .ipv6_addresses()
                        .iter()
                        .filter_map(|address| address.ipv6_address()),
                ),
            )
            .field(
                "Security groups",
                groups(
                    interface
                        .groups()
                        .iter()
                        .map(|group| (group.group_name(), group.group_id())),
                ),
            ),
        Section::new("Attachment")
            .field("Attached to", attached_to(interface))
            .field(
                "Status",
                attachment
                    .and_then(|attachment| attachment.status())
                    .map(|status| status.as_str())
                    .unwrap_or_default(),
            )
            .field_opt(
                "Device index",
                attachment
                    .and_then(|attachment| attachment.device_index())
                    .map(|index| index.to_string()),
            )
            .field(
                "Attached",
                when(attachment.and_then(|attachment| attachment.attach_time())),
            )
            .field(
                "Deleted with the instance",
                yes_no(attachment.and_then(|attachment| attachment.delete_on_termination())),
            ),
        tags(interface.tag_set()),
    ]
}

pub(crate) fn peering_details(connection: &VpcPeeringConnection) -> Vec<Section> {
    let side = |title: &str, info: Option<&VpcPeeringConnectionVpcInfo>| {
        let section = Section::new(title);
        let Some(info) = info else {
            return section;
        };
        let more_ranges = info
            .cidr_block_set()
            .iter()
            .filter_map(|range| range.cidr_block())
            .filter(|range| Some(*range) != info.cidr_block());
        section
            .field_opt("VPC", info.vpc_id())
            .field_opt("CIDR", info.cidr_block())
            .field("More CIDRs", joined(more_ranges))
            .field_opt("Region", info.region())
            .field_opt("Account", info.owner_id())
    };
    let status = connection.status();
    vec![
        Section::new("Peering connection")
            .field_opt("ID", connection.vpc_peering_connection_id())
            .field_opt("Name", name_tag(connection.tags()))
            .field(
                "Status",
                status
                    .and_then(|status| status.code())
                    .map(|code| code.as_str())
                    .unwrap_or_default(),
            )
            .field_opt("Message", status.and_then(|status| status.message()))
            .field("Expires", when(connection.expiration_time())),
        side("Requester", connection.requester_vpc_info()),
        side("Accepter", connection.accepter_vpc_info()),
        tags(connection.tags()),
    ]
}

#[cfg(test)]
mod tests {
    use aws_sdk_ec2::types::{
        IcmpTypeCode, NetworkInterfaceAssociation, NetworkInterfaceAttachment,
        NetworkInterfacePrivateIpAddress, PortRange, RouteTableAssociation, RuleAction, Tag,
    };

    use super::*;

    fn route(destination: &str, gateway: &str) -> Route {
        Route::builder()
            .destination_cidr_block(destination)
            .gateway_id(gateway)
            .state(RouteState::Active)
            .build()
    }

    fn table(id: &str, routes: Vec<Route>, associations: Vec<RouteTableAssociation>) -> RouteTable {
        RouteTable::builder()
            .route_table_id(id)
            .vpc_id("vpc-1")
            .set_routes(Some(routes))
            .set_associations(Some(associations))
            .build()
    }

    fn main() -> RouteTableAssociation {
        RouteTableAssociation::builder().main(true).build()
    }

    fn with(subnet: &str) -> RouteTableAssociation {
        RouteTableAssociation::builder().subnet_id(subnet).build()
    }

    fn tables() -> Vec<RouteTable> {
        let local = || route("172.31.0.0/16", "local");
        vec![
            table(
                "rtb-main",
                vec![local(), route("0.0.0.0/0", "igw-1")],
                vec![main()],
            ),
            table(
                "rtb-nat",
                vec![
                    local(),
                    Route::builder()
                        .destination_cidr_block("0.0.0.0/0")
                        .nat_gateway_id("nat-1")
                        .build(),
                ],
                vec![with("subnet-private")],
            ),
            table("rtb-data", vec![local()], vec![with("subnet-data")]),
        ]
    }

    #[test]
    fn a_subnet_is_public_private_or_isolated_by_its_default_route() {
        let tables = tables();
        let kind = |subnet: &str| table_of(subnet, "vpc-1", &tables).map(exposure);
        assert_eq!(kind("subnet-private"), Some("private"));
        assert_eq!(kind("subnet-data"), Some("isolated"));
        assert_eq!(
            kind("subnet-default"),
            Some("public"),
            "without a table of its own it uses the main one"
        );
        assert_eq!(
            table_of("subnet-x", "vpc-other", &tables).map(exposure),
            None,
            "the main table of another VPC says nothing"
        );
    }

    #[test]
    fn only_a_working_route_to_an_internet_gateway_makes_a_subnet_public() {
        let exposure_of = |routes: Vec<Route>| exposure(&table("rtb-1", routes, vec![]));
        let blackhole = Route::builder()
            .destination_cidr_block("0.0.0.0/0")
            .gateway_id("igw-gone")
            .state(RouteState::Blackhole)
            .build();
        assert_eq!(exposure_of(vec![blackhole]), "isolated");
        let outbound_ipv6 = Route::builder()
            .destination_ipv6_cidr_block("::/0")
            .egress_only_internet_gateway_id("eigw-1")
            .build();
        assert_eq!(exposure_of(vec![outbound_ipv6.clone()]), "private");
        let ipv6 = Route::builder()
            .destination_ipv6_cidr_block("::/0")
            .gateway_id("igw-1")
            .build();
        assert_eq!(exposure_of(vec![outbound_ipv6, ipv6]), "public");
        let transit = Route::builder()
            .destination_cidr_block("0.0.0.0/0")
            .transit_gateway_id("tgw-1")
            .build();
        assert_eq!(exposure_of(vec![transit]), "private");
        // only part of the internet is no default route
        assert_eq!(exposure_of(vec![route("10.0.0.0/8", "igw-1")]), "isolated");
        assert_eq!(
            exposure_of(vec![route("0.0.0.0/0", "vgw-1")]),
            "private",
            "a VPN gateway is a gateway too, but not the internet"
        );
    }

    #[test]
    fn subnets_show_their_type_and_lead_to_their_network_interfaces() {
        let subnet = Subnet::builder()
            .subnet_id("subnet-private")
            .vpc_id("vpc-1")
            .cidr_block("172.31.48.0/20")
            .availability_zone("eu-central-1a")
            .available_ip_address_count(4089)
            .tags(Tag::builder().key("Name").value("shop-private-a").build())
            .build();
        let item = subnet_item(&subnet, &tables());
        assert_eq!(item.name, "shop-private-a");
        let cells: Vec<&str> = item.cells.iter().map(|cell| cell.text.as_str()).collect();
        assert_eq!(
            cells,
            [
                "shop-private-a",
                "subnet-private",
                "private",
                "172.31.48.0/20",
                "eu-central-1a",
                "4089",
                "vpc-1"
            ]
        );
        assert_eq!(
            item.open,
            Some((
                Kind::NetworkInterfaces,
                Scope::Subnet("subnet-private".into())
            ))
        );
        let unknown = subnet_item(&subnet, &[]);
        assert_eq!(unknown.cells[2].text, "", "no route tables, no type");
    }

    #[test]
    fn routes_name_where_they_lead() {
        let cells = |route: &Route| {
            route_item(route)
                .cells
                .iter()
                .map(|cell| cell.text.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            cells(&route("172.31.0.0/16", "local")),
            ["172.31.0.0/16", "local", "active", "no"]
        );
        let nat_instance = Route::builder()
            .destination_cidr_block("0.0.0.0/0")
            .network_interface_id("eni-1")
            .instance_id("i-1")
            .state(RouteState::Blackhole)
            .build();
        assert_eq!(
            cells(&nat_instance),
            ["0.0.0.0/0", "eni-1 (i-1)", "blackhole", "no"]
        );
        let endpoint = Route::builder()
            .destination_prefix_list_id("pl-6ea54007")
            .gateway_id("vpce-1")
            .state(RouteState::Active)
            .build();
        let item = route_item(&endpoint);
        assert_eq!(item.id, "pl-6ea54007");
        assert_eq!(item.name, "pl-6ea54007 → vpce-1");
        let propagated = Route::builder()
            .destination_cidr_block("10.0.0.0/8")
            .gateway_id("vgw-1")
            .origin(RouteOrigin::EnableVgwRoutePropagation)
            .state(RouteState::Active)
            .build();
        assert_eq!(cells(&propagated)[3], "yes");
        let peering = Route::builder()
            .destination_cidr_block("10.20.0.0/16")
            .vpc_peering_connection_id("pcx-1")
            .build();
        assert_eq!(target(&peering), "pcx-1");
    }

    #[test]
    fn route_tables_count_their_subnets_and_routes() {
        let tables = tables();
        let cells = |table: &RouteTable| {
            route_table_item(table)
                .cells
                .iter()
                .map(|cell| cell.text.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            cells(&tables[0]),
            ["", "rtb-main", "vpc-1", "yes", "0", "2"]
        );
        assert_eq!(cells(&tables[1]), ["", "rtb-nat", "vpc-1", "no", "1", "2"]);
        assert_eq!(
            route_table_item(&tables[1]).open,
            Some((Kind::Routes, Scope::RouteTable("rtb-nat".into())))
        );
    }

    fn entry(number: i32, egress: bool, protocol: &str, action: RuleAction) -> NetworkAclEntry {
        NetworkAclEntry::builder()
            .rule_number(number)
            .egress(egress)
            .protocol(protocol)
            .cidr_block("0.0.0.0/0")
            .rule_action(action)
            .build()
    }

    #[test]
    fn acl_rules_come_in_the_order_they_are_tried() {
        let https = NetworkAclEntry::builder()
            .rule_number(100)
            .egress(false)
            .protocol("6")
            .port_range(PortRange::builder().from(443).to(443).build())
            .cidr_block("0.0.0.0/0")
            .rule_action(RuleAction::Allow)
            .build();
        let entries = vec![
            entry(LAST_RULE, true, "-1", RuleAction::Deny),
            entry(LAST_RULE, false, "-1", RuleAction::Deny),
            entry(100, true, "-1", RuleAction::Allow),
            https,
        ];
        let items: Vec<Item> = in_order(&entries).into_iter().map(acl_rule_item).collect();
        let ids: Vec<&str> = items.iter().map(|item| item.id.as_str()).collect();
        assert_eq!(ids, ["in 100", "in 32767", "out 100", "out 32767"]);
        let cells: Vec<&str> = items[0]
            .cells
            .iter()
            .map(|cell| cell.text.as_str())
            .collect();
        assert_eq!(
            cells,
            ["inbound", "100", "tcp", "443", "0.0.0.0/0", "allow"]
        );
        assert_eq!(items[1].cells[1].text, "*", "the rule that ends every ACL");
        assert_eq!(items[1].cells[5].tone, Tone::Bad);
        assert_eq!(items[1].name, "in * all all 0.0.0.0/0 deny");
    }

    #[test]
    fn acl_rules_show_ports_or_icmp_types() {
        let with_ports = |from: i32, to: i32| {
            ports(
                &NetworkAclEntry::builder()
                    .port_range(PortRange::builder().from(from).to(to).build())
                    .build(),
            )
        };
        assert_eq!(with_ports(1024, 65535), "1024-65535");
        assert_eq!(with_ports(22, 22), "22");
        assert_eq!(with_ports(0, 65535), "all");
        let icmp = |kind: i32, code: i32| {
            ports(
                &NetworkAclEntry::builder()
                    .icmp_type_code(IcmpTypeCode::builder().r#type(kind).code(code).build())
                    .build(),
            )
        };
        assert_eq!(icmp(-1, -1), "all");
        assert_eq!(icmp(8, -1), "type 8");
        assert_eq!(icmp(3, 4), "type 3/4");
        assert_eq!(ports(&NetworkAclEntry::builder().build()), "all");
        assert_eq!(protocol("17"), "udp");
        assert_eq!(protocol("47"), "47");
    }

    #[test]
    fn network_interfaces_say_what_they_belong_to() {
        let interface = NetworkInterface::builder()
            .network_interface_id("eni-1")
            .description("Primary network interface")
            .private_ip_address("172.31.11.83")
            .private_ip_addresses(NetworkInterfacePrivateIpAddress::builder().build())
            .private_ip_addresses(NetworkInterfacePrivateIpAddress::builder().build())
            .association(
                NetworkInterfaceAssociation::builder()
                    .public_ip("203.0.113.10")
                    .build(),
            )
            .attachment(
                NetworkInterfaceAttachment::builder()
                    .instance_id("i-1")
                    .instance_owner_id("111122223333")
                    .build(),
            )
            .build();
        let item = network_interface_item(&interface);
        let cells: Vec<&str> = item.cells.iter().map(|cell| cell.text.as_str()).collect();
        assert_eq!(
            cells,
            [
                "Primary network interface",
                "172.31.11.83",
                "i-1",
                "",
                "eni-1",
                "203.0.113.10",
                "",
                ""
            ]
        );
        assert_eq!(item.name, "Primary network interface");
        let of_a_service = NetworkInterface::builder()
            .network_interface_id("eni-2")
            .private_ip_address("172.31.0.9")
            .attachment(
                NetworkInterfaceAttachment::builder()
                    .instance_owner_id("amazon-elb")
                    .build(),
            )
            .build();
        assert_eq!(attached_to(&of_a_service), "amazon-elb");
        assert_eq!(
            network_interface_item(&of_a_service).name,
            "eni-2",
            "no description, no name"
        );
    }

    #[test]
    fn endpoints_show_the_service_without_what_all_start_with() {
        assert_eq!(short_service("com.amazonaws.eu-central-1.s3"), "s3");
        assert_eq!(
            short_service("com.amazonaws.us-gov-west-1.ecr.dkr"),
            "ecr.dkr"
        );
        // the service of somebody else is known by its whole name
        let other = "com.amazonaws.vpce.eu-central-1.vpce-svc-0abc";
        assert_eq!(short_service(other), other);
        assert_eq!(
            short_service("aws.sagemaker.eu-central-1.notebook"),
            "aws.sagemaker.eu-central-1.notebook"
        );
        let endpoint = VpcEndpoint::builder()
            .vpc_endpoint_id("vpce-1")
            .service_name("com.amazonaws.eu-central-1.ssm")
            .state(aws_sdk_ec2::types::State::PendingAcceptance)
            .build();
        let item = endpoint_item(&endpoint);
        assert_eq!(item.cells[2].text, "ssm");
        assert_eq!(item.cells[4].text, "pendingAcceptance");
        assert_eq!(item.cells[4].tone, Tone::Warn);
        // what the API really sends is no state the SDK knows
        let available = VpcEndpoint::builder()
            .state(aws_sdk_ec2::types::State::from("available"))
            .build();
        assert_eq!(endpoint_state(&available), "available");
        assert_eq!(endpoint_item(&available).cells[4].tone, Tone::Good);
    }

    #[test]
    fn a_peering_connection_shows_both_sides() {
        use aws_sdk_ec2::types::{
            VpcPeeringConnectionStateReason, VpcPeeringConnectionStateReasonCode,
        };
        let side = |vpc: &str, range: &str| {
            VpcPeeringConnectionVpcInfo::builder()
                .vpc_id(vpc)
                .cidr_block(range)
                .build()
        };
        let connection = VpcPeeringConnection::builder()
            .vpc_peering_connection_id("pcx-1")
            .status(
                VpcPeeringConnectionStateReason::builder()
                    .code(VpcPeeringConnectionStateReasonCode::PendingAcceptance)
                    .build(),
            )
            .requester_vpc_info(side("vpc-1", "10.0.0.0/16"))
            .accepter_vpc_info(side("vpc-2", "10.1.0.0/16"))
            .build();
        let item = peering_item(&connection);
        let cells: Vec<&str> = item.cells.iter().map(|cell| cell.text.as_str()).collect();
        assert_eq!(
            cells,
            [
                "",
                "pending-acceptance",
                "vpc-1",
                "vpc-2",
                "pcx-1",
                "10.0.0.0/16",
                "10.1.0.0/16"
            ]
        );
        assert_eq!(item.cells[1].tone, Tone::Warn);
        assert_eq!(item.name, "pcx-1", "without a Name tag it goes by its ID");
    }

    #[test]
    fn an_attached_internet_gateway_is_called_attached() {
        use aws_sdk_ec2::types::{AttachmentStatus, InternetGatewayAttachment};
        let attached = InternetGateway::builder()
            .internet_gateway_id("igw-1")
            .attachments(
                InternetGatewayAttachment::builder()
                    .vpc_id("vpc-1")
                    .state(AttachmentStatus::from("available"))
                    .build(),
            )
            .build();
        let item = internet_gateway_item(&attached);
        assert_eq!(item.cells[2].text, "attached");
        assert_eq!(item.cells[3].text, "vpc-1");
        let loose = InternetGateway::builder()
            .internet_gateway_id("igw-2")
            .build();
        assert_eq!(internet_gateway_item(&loose).cells[2].text, "detached");
    }
}
