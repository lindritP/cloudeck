//! The network of the demo and what its instances are made from, built as the EC2 API returns them: the lists and
//! details come out of the same code as the real ones.
//!
//! Two VPCs. `shop` is the account's default VPC with the instances in its public subnets, private subnets behind a
//! NAT gateway and one isolated subnet for the database; `intranet` is peered with it.

use aws_sdk_ec2::types::{
    ArchitectureValues, AttachmentStatus, BlockDeviceMapping, ConnectivityType, DeviceType,
    DnsEntry, EbsBlockDevice, GroupIdentifier, Image, ImageState, InstanceType, InternetGateway,
    InternetGatewayAttachment, KeyPairInfo, KeyType, LaunchTemplate, LaunchTemplateHttpTokensState,
    LaunchTemplateIamInstanceProfileSpecification, LaunchTemplateInstanceMetadataOptions,
    NatGateway, NatGatewayAddress, NatGatewayState, NetworkAcl, NetworkAclAssociation,
    NetworkAclEntry, NetworkInterface, NetworkInterfaceAssociation, NetworkInterfaceAttachment,
    NetworkInterfacePrivateIpAddress, NetworkInterfaceStatus, NetworkInterfaceType, PortRange,
    ResponseLaunchTemplateData, Route, RouteOrigin, RouteState, RouteTable, RouteTableAssociation,
    RuleAction, SecurityGroupIdentifier, Snapshot, SnapshotState, State, StorageTier, Subnet,
    SubnetState, Tag, Tenancy, VirtualizationType, VolumeType, Vpc, VpcCidrBlockAssociation,
    VpcEndpoint, VpcEndpointType, VpcPeeringConnection, VpcPeeringConnectionStateReason,
    VpcPeeringConnectionStateReasonCode, VpcPeeringConnectionVpcInfo, VpcState,
};
use aws_smithy_types::DateTime;
use jiff::{SignedDuration, Timestamp};

use super::{GROUPS, INSTANCES};
use crate::{
    resource::{Item, Kind, Scope, Section},
    services::{ec2, vpc},
};

const ACCOUNT: &str = "111122223333";
const REGION: &str = "eu-central-1";
/// The VPC of everything the demo had before it had VPCs.
pub(super) const SHOP: &str = "vpc-0d3m00000000001";
const INTRANET: &str = "vpc-0d3m00000000002";
/// The connection of a route that outlived it.
const DELETED_PEERING: &str = "pcx-0d3m0000000000009";
/// The prefix list of S3 in this region, which a gateway endpoint routes to.
const S3_PREFIXES: &str = "pl-6ea54007";

/// `subnet-0d3m0000000000004` for `("subnet", 4)`.
fn id(prefix: &str, number: usize) -> String {
    format!("{prefix}-0d3m0{number:012}")
}

fn named(name: &str) -> Option<Vec<Tag>> {
    (!name.is_empty()).then(|| {
        vec![
            Tag::builder().key("Name").value(name).build(),
            Tag::builder()
                .key("Project")
                .value(if name.starts_with("intranet") || name == "bastion" {
                    "intranet"
                } else {
                    "acme-shop"
                })
                .build(),
        ]
    })
}

fn time(at: Timestamp) -> DateTime {
    DateTime::from_secs(at.as_second())
}

fn vpcs() -> Vec<Vpc> {
    [
        (SHOP, "shop", "172.31.0.0/16", true),
        (INTRANET, "intranet", "10.20.0.0/16", false),
    ]
    .into_iter()
    .map(|(id, name, range, default)| {
        Vpc::builder()
            .vpc_id(id)
            .cidr_block(range)
            .cidr_block_association_set(
                VpcCidrBlockAssociation::builder().cidr_block(range).build(),
            )
            .state(VpcState::Available)
            .is_default(default)
            .instance_tenancy(Tenancy::Default)
            .dhcp_options_id("dopt-0d3m0000000000001")
            .owner_id(ACCOUNT)
            .set_tags(named(name))
            .build()
    })
    .collect()
}

/// A subnet of the demo: its number, name, VPC, range, zone, and whether what starts in it gets a public address.
type DemoSubnet = (usize, &'static str, &'static str, &'static str, char, bool);

const SUBNETS: [DemoSubnet; 8] = [
    (1, "shop-public-a", SHOP, "172.31.0.0/20", 'a', true),
    (2, "shop-public-b", SHOP, "172.31.16.0/20", 'b', true),
    (3, "shop-public-c", SHOP, "172.31.32.0/20", 'c', true),
    (4, "shop-private-a", SHOP, "172.31.48.0/20", 'a', false),
    (5, "shop-private-b", SHOP, "172.31.64.0/20", 'b', false),
    (6, "shop-data-a", SHOP, "172.31.80.0/24", 'a', false),
    (7, "intranet-a", INTRANET, "10.20.0.0/24", 'a', false),
    (8, "intranet-b", INTRANET, "10.20.1.0/24", 'b', false),
];

fn subnet_id(number: usize) -> String {
    id("subnet", number)
}

fn zone(letter: char) -> String {
    format!("{REGION}{letter}")
}

/// The VPC and the zone of a subnet of the demo.
fn place(subnet: usize) -> (&'static str, String) {
    let (_, _, vpc, _, letter, _) = SUBNETS[subnet - 1];
    (vpc, zone(letter))
}

/// The subnet of the demo an instance with this address is in: the public one of its zone.
fn subnet_of(zone: &str) -> usize {
    SUBNETS
        .iter()
        .find(|(_, name, _, _, letter, _)| name.contains("public") && zone.ends_with(*letter))
        .map_or(1, |subnet| subnet.0)
}

/// AWS keeps five addresses of every subnet for itself.
fn free_addresses(range: &str, used: usize) -> i32 {
    let prefix: u32 = range
        .split_once('/')
        .and_then(|(_, prefix)| prefix.parse().ok())
        .unwrap_or(32);
    (1 << (32 - prefix)) - 5 - used as i32
}

fn subnets() -> Vec<Subnet> {
    let interfaces = network_interfaces();
    SUBNETS
        .iter()
        .map(|&(number, name, vpc, range, letter, public)| {
            let id = subnet_id(number);
            let used = interfaces
                .iter()
                .filter(|interface| interface.subnet_id() == Some(id.as_str()))
                .count();
            Subnet::builder()
                .subnet_id(&id)
                .vpc_id(vpc)
                .cidr_block(range)
                .availability_zone(zone(letter))
                .availability_zone_id(format!("euc1-az{}", letter as u8 - b'a' + 1))
                .available_ip_address_count(free_addresses(range, used))
                .state(SubnetState::Available)
                .map_public_ip_on_launch(public)
                .default_for_az(public)
                .owner_id(ACCOUNT)
                .set_tags(named(name))
                .build()
        })
        .collect()
}

fn route(destination: &str) -> aws_sdk_ec2::types::builders::RouteBuilder {
    let route = Route::builder()
        .state(RouteState::Active)
        .origin(RouteOrigin::CreateRoute);
    if destination.starts_with("pl-") {
        route.destination_prefix_list_id(destination)
    } else {
        route.destination_cidr_block(destination)
    }
}

fn local(range: &str) -> Route {
    route(range)
        .gateway_id("local")
        .origin(RouteOrigin::CreateRouteTable)
        .build()
}

fn route_tables() -> Vec<RouteTable> {
    let peering = id("pcx", 1);
    let table = |number: usize, name: &str, vpc: &str, subnets: &[usize], routes: Vec<Route>| {
        let table_id = id("rtb", number);
        let mut associations: Vec<RouteTableAssociation> = subnets
            .iter()
            .map(|subnet| {
                RouteTableAssociation::builder()
                    .route_table_id(&table_id)
                    .subnet_id(subnet_id(*subnet))
                    .main(false)
                    .build()
            })
            .collect();
        // the main table of a VPC serves the subnets no other table is associated with
        if subnets.is_empty() {
            associations.push(
                RouteTableAssociation::builder()
                    .route_table_id(&table_id)
                    .main(true)
                    .build(),
            );
        }
        RouteTable::builder()
            .route_table_id(&table_id)
            .vpc_id(vpc)
            .owner_id(ACCOUNT)
            .set_routes(Some(routes))
            .set_associations(Some(associations))
            .set_tags(named(name))
            .build()
    };
    vec![
        table(
            1,
            "",
            SHOP,
            &[],
            vec![
                local("172.31.0.0/16"),
                route("0.0.0.0/0").gateway_id(id("igw", 1)).build(),
                route("10.20.0.0/16")
                    .vpc_peering_connection_id(&peering)
                    .build(),
            ],
        ),
        table(
            2,
            "shop-private",
            SHOP,
            &[4, 5],
            vec![
                local("172.31.0.0/16"),
                route("0.0.0.0/0").nat_gateway_id(id("nat", 1)).build(),
                route("10.20.0.0/16")
                    .vpc_peering_connection_id(&peering)
                    .build(),
                route(S3_PREFIXES).gateway_id(id("vpce", 1)).build(),
            ],
        ),
        table(3, "shop-data", SHOP, &[6], vec![local("172.31.0.0/16")]),
        table(
            4,
            "intranet",
            INTRANET,
            &[],
            vec![
                local("10.20.0.0/16"),
                route("172.31.0.0/16")
                    .vpc_peering_connection_id(&peering)
                    .build(),
                route("10.30.0.0/16")
                    .vpc_peering_connection_id(DELETED_PEERING)
                    .state(RouteState::Blackhole)
                    .build(),
            ],
        ),
    ]
}

fn internet_gateways() -> Vec<InternetGateway> {
    vec![
        InternetGateway::builder()
            .internet_gateway_id(id("igw", 1))
            .owner_id(ACCOUNT)
            .attachments(
                InternetGatewayAttachment::builder()
                    .vpc_id(SHOP)
                    // what the API calls an attached gateway
                    .state(AttachmentStatus::from("available"))
                    .build(),
            )
            .set_tags(named("shop"))
            .build(),
        InternetGateway::builder()
            .internet_gateway_id(id("igw", 2))
            .owner_id(ACCOUNT)
            .set_tags(named("old-test"))
            .build(),
    ]
}

/// The addresses of the NAT gateway: its Elastic IP is in the list of those too.
pub(super) const NAT_PUBLIC_IP: &str = "203.0.113.20";
pub(super) const NAT_PRIVATE_IP: &str = "172.31.5.10";

pub(super) fn nat_allocation() -> String {
    id("eipalloc", 3)
}

fn nat_gateways(now: Timestamp) -> Vec<NatGateway> {
    vec![
        NatGateway::builder()
            .nat_gateway_id(id("nat", 1))
            .state(NatGatewayState::Available)
            .connectivity_type(ConnectivityType::Public)
            .subnet_id(subnet_id(1))
            .vpc_id(SHOP)
            .create_time(time(now - SignedDuration::from_hours(24 * 380)))
            .nat_gateway_addresses(
                NatGatewayAddress::builder()
                    .public_ip(NAT_PUBLIC_IP)
                    .private_ip(NAT_PRIVATE_IP)
                    .allocation_id(nat_allocation())
                    .network_interface_id(id("eni", 5))
                    .is_primary(true)
                    .build(),
            )
            .set_tags(named("shop-nat-a"))
            .build(),
    ]
}

fn endpoints(now: Timestamp) -> Vec<VpcEndpoint> {
    let endpoint = |number: usize, name: &str, service: &str, kind: VpcEndpointType| {
        VpcEndpoint::builder()
            .vpc_endpoint_id(id("vpce", number))
            .service_name(format!("com.amazonaws.{REGION}.{service}"))
            .vpc_endpoint_type(kind)
            .vpc_id(SHOP)
            .owner_id(ACCOUNT)
            .creation_timestamp(time(now - SignedDuration::from_hours(24 * 300)))
            .set_tags(named(name))
    };
    let with_interfaces = |number: usize, name: &str, service: &str, state: State| {
        endpoint(number, name, service, VpcEndpointType::Interface)
            .state(state)
            .subnet_ids(subnet_id(4))
            .subnet_ids(subnet_id(5))
            .groups(
                SecurityGroupIdentifier::builder()
                    .group_id(GROUPS[2].0)
                    .group_name(GROUPS[2].1)
                    .build(),
            )
            .private_dns_enabled(true)
            .dns_entries(
                DnsEntry::builder()
                    .dns_name(format!(
                        "{}-0d3m0000.{service}.{REGION}.vpce.amazonaws.com",
                        id("vpce", number)
                    ))
                    .build(),
            )
    };
    vec![
        endpoint(1, "shop-s3", "s3", VpcEndpointType::Gateway)
            .state(State::Available)
            .route_table_ids(id("rtb", 2))
            .private_dns_enabled(false)
            .policy_document(
                r#"{"Version":"2008-10-17","Statement":[{"Effect":"Allow","Principal":"*","Action":"*","Resource":"*"}]}"#,
            )
            .build(),
        with_interfaces(2, "shop-ssm", "ssm", State::Available)
            .network_interface_ids(id("eni", 9))
            .network_interface_ids(id("eni", 10))
            .build(),
        with_interfaces(3, "shop-ecr", "ecr.dkr", State::Pending).build(),
    ]
}

/// A rule of a network ACL of the demo: direction, number, protocol number, ports, range and whether it allows.
type DemoRule = (
    bool,
    i32,
    &'static str,
    Option<(i32, i32)>,
    &'static str,
    bool,
);

const OUT: bool = true;
const IN: bool = false;
/// The rule that ends every network ACL.
const LAST: i32 = 32767;

/// The rules a default network ACL comes with: everything is allowed.
const OPEN: [DemoRule; 4] = [
    (IN, 100, "-1", None, "0.0.0.0/0", true),
    (IN, LAST, "-1", None, "0.0.0.0/0", false),
    (OUT, 100, "-1", None, "0.0.0.0/0", true),
    (OUT, LAST, "-1", None, "0.0.0.0/0", false),
];

/// Only PostgreSQL from the private subnets, and the answers back to them.
const DATABASE_ONLY: [DemoRule; 6] = [
    (IN, 100, "6", Some((5432, 5432)), "172.31.48.0/20", true),
    (IN, 110, "6", Some((5432, 5432)), "172.31.64.0/20", true),
    (IN, LAST, "-1", None, "0.0.0.0/0", false),
    (OUT, 100, "6", Some((1024, 65535)), "172.31.48.0/20", true),
    (OUT, 110, "6", Some((1024, 65535)), "172.31.64.0/20", true),
    (OUT, LAST, "-1", None, "0.0.0.0/0", false),
];

fn network_acls() -> Vec<NetworkAcl> {
    let acl =
        |number: usize, name: &str, vpc: &str, subnets: &[usize], rules: &[DemoRule]| {
            let acl_id = id("acl", number);
            NetworkAcl::builder()
                .network_acl_id(&acl_id)
                .vpc_id(vpc)
                .is_default(name.is_empty())
                .owner_id(ACCOUNT)
                .set_associations(Some(
                    subnets
                        .iter()
                        .map(|subnet| {
                            NetworkAclAssociation::builder()
                                .network_acl_id(&acl_id)
                                .subnet_id(subnet_id(*subnet))
                                .build()
                        })
                        .collect(),
                ))
                .set_entries(Some(
                    rules
                        .iter()
                        .map(|&(egress, number, protocol, ports, range, allow)| {
                            NetworkAclEntry::builder()
                                .egress(egress)
                                .rule_number(number)
                                .protocol(protocol)
                                .set_port_range(ports.map(|(from, to)| {
                                    PortRange::builder().from(from).to(to).build()
                                }))
                                .cidr_block(range)
                                .rule_action(if allow {
                                    RuleAction::Allow
                                } else {
                                    RuleAction::Deny
                                })
                                .build()
                        })
                        .collect(),
                ))
                .set_tags(named(name))
                .build()
        };
    vec![
        acl(1, "", SHOP, &[1, 2, 3, 4, 5], &OPEN),
        acl(2, "shop-data", SHOP, &[6], &DATABASE_ONLY),
        acl(3, "", INTRANET, &[7, 8], &OPEN),
    ]
}

/// A network interface of the demo that belongs to a service, not to an instance: its description, type, private
/// and public address, the service it is attached to and its subnet.
type ServiceInterface = (
    &'static str,
    NetworkInterfaceType,
    &'static str,
    &'static str,
    &'static str,
    usize,
);

fn service_interfaces() -> Vec<ServiceInterface> {
    use NetworkInterfaceType::{Interface, NetworkLoadBalancer, VpcEndpoint};
    vec![
        (
            "Interface for NAT Gateway nat-0d3m0000000000001",
            // as the API writes it, which is not how the SDK knows it
            NetworkInterfaceType::from("nat_gateway"),
            NAT_PRIVATE_IP,
            NAT_PUBLIC_IP,
            "amazon-aws",
            1,
        ),
        (
            "ELB app/shop-alb/50dc6c495c0c9188",
            Interface,
            "172.31.3.77",
            "203.0.113.31",
            "amazon-elb",
            1,
        ),
        (
            "ELB app/shop-alb/50dc6c495c0c9188",
            Interface,
            "172.31.19.120",
            "203.0.113.32",
            "amazon-elb",
            2,
        ),
        (
            "RDSNetworkInterface",
            Interface,
            "172.31.80.14",
            "",
            "amazon-rds",
            6,
        ),
        (
            "VPC Endpoint Interface vpce-0d3m0000000000002",
            VpcEndpoint,
            "172.31.50.9",
            "",
            "amazon-aws",
            4,
        ),
        (
            "VPC Endpoint Interface vpce-0d3m0000000000002",
            VpcEndpoint,
            "172.31.66.31",
            "",
            "amazon-aws",
            5,
        ),
        // left behind by an instance that is gone
        ("old worker", Interface, "172.31.70.5", "", "", 5),
        (
            "ELB net/intranet-nlb/73e2d6bc24d8a067",
            NetworkLoadBalancer,
            "10.20.0.25",
            "",
            "amazon-aws",
            7,
        ),
    ]
}

fn interface(
    number: usize,
    private: &str,
    public: &str,
    subnet: usize,
) -> aws_sdk_ec2::types::builders::NetworkInterfaceBuilder {
    let (vpc, zone) = place(subnet);
    NetworkInterface::builder()
        .network_interface_id(id("eni", number))
        .private_ip_address(private)
        .private_ip_addresses(
            NetworkInterfacePrivateIpAddress::builder()
                .private_ip_address(private)
                .primary(true)
                .build(),
        )
        .set_association((!public.is_empty()).then(|| {
            NetworkInterfaceAssociation::builder()
                .public_ip(public)
                .build()
        }))
        .subnet_id(subnet_id(subnet))
        .vpc_id(vpc)
        .availability_zone(zone)
        .mac_address(format!("06:d3:00:00:00:{number:02x}"))
        .owner_id(ACCOUNT)
}

fn network_interfaces() -> Vec<NetworkInterface> {
    let attached = || {
        NetworkInterfaceAttachment::builder()
            .status(AttachmentStatus::Attached)
            .device_index(0)
    };
    let of_instances = INSTANCES.iter().enumerate().map(|(index, instance)| {
        // the bastion's has no description, only the tag
        let (description, name) = match instance.name {
            "bastion" => ("", "bastion"),
            _ => ("Primary network interface", ""),
        };
        interface(
            index + 1,
            instance.private_ip,
            instance.public_ip,
            subnet_of(instance.zone),
        )
        .description(description)
        .status(NetworkInterfaceStatus::InUse)
        .interface_type(NetworkInterfaceType::Interface)
        .attachment(
            attached()
                .instance_id(instance.id)
                .instance_owner_id(ACCOUNT)
                .delete_on_termination(true)
                .build(),
        )
        .set_groups(Some(
            instance
                .groups
                .iter()
                .map(|group| {
                    let name = GROUPS
                        .iter()
                        .find(|(id, ..)| id == group)
                        .map_or("", |(_, name, ..)| name);
                    GroupIdentifier::builder()
                        .group_id(*group)
                        .group_name(name)
                        .build()
                })
                .collect(),
        ))
        .source_dest_check(true)
        .requester_managed(false)
        .set_tag_set(named(name))
        .build()
    });
    let of_services = service_interfaces().into_iter().enumerate().map(
        |(index, (description, kind, private, public, service, subnet))| {
            let in_use = !service.is_empty();
            interface(INSTANCES.len() + index + 1, private, public, subnet)
                .description(description)
                .status(if in_use {
                    NetworkInterfaceStatus::InUse
                } else {
                    NetworkInterfaceStatus::Available
                })
                .interface_type(kind)
                .set_attachment(in_use.then(|| attached().instance_owner_id(service).build()))
                .source_dest_check(true)
                .requester_managed(in_use)
                .build()
        },
    );
    of_instances.chain(of_services).collect()
}

fn peering_connections() -> Vec<VpcPeeringConnection> {
    let side = |vpc: &str, range: &str| {
        VpcPeeringConnectionVpcInfo::builder()
            .vpc_id(vpc)
            .cidr_block(range)
            .owner_id(ACCOUNT)
            .region(REGION)
            .build()
    };
    vec![
        VpcPeeringConnection::builder()
            .vpc_peering_connection_id(id("pcx", 1))
            .status(
                VpcPeeringConnectionStateReason::builder()
                    .code(VpcPeeringConnectionStateReasonCode::Active)
                    .message("Active")
                    .build(),
            )
            .requester_vpc_info(side(SHOP, "172.31.0.0/16"))
            .accepter_vpc_info(side(INTRANET, "10.20.0.0/16"))
            .set_tags(named("shop-intranet"))
            .build(),
    ]
}

/// `CreateImage` names what it made the snapshot for.
fn made_for(instance: usize, image: usize) -> String {
    format!(
        "Created by CreateImage({}) for {}",
        INSTANCES[instance].id,
        id("ami", image)
    )
}

fn snapshots(now: Timestamp) -> Vec<Snapshot> {
    let snapshot =
        |number: usize, name: &str, size: i32, volume: usize, hours: i64, description: String| {
            let started = now - SignedDuration::from_hours(hours);
            Snapshot::builder()
                .snapshot_id(id("snap", number))
                .volume_id(id("vol", volume))
                .volume_size(size)
                .state(SnapshotState::Completed)
                .progress("100%")
                .start_time(time(started))
                .completion_time(time(started + SignedDuration::from_mins(7)))
                .description(description)
                .encrypted(true)
                .storage_tier(StorageTier::Standard)
                .owner_id(ACCOUNT)
                .set_tags(named(name))
        };
    vec![
        snapshot(4, "", 50, 2, 1, made_for(2, 2))
            .state(SnapshotState::Pending)
            .progress("42%")
            .set_completion_time(None)
            .build(),
        snapshot(
            3,
            "",
            30,
            0,
            10,
            "This snapshot is created by the AWS Backup service.".into(),
        )
        .build(),
        snapshot(1, "shop-web-base", 30, 0, 24 * 20, made_for(0, 1)).build(),
        snapshot(
            2,
            "old-data-final",
            100,
            99,
            24 * 30,
            "The last state of old-data".into(),
        )
        .build(),
        snapshot(5, "", 30, 3, 24 * 160, made_for(3, 3)).build(),
    ]
}

/// A date as the API writes those of an AMI.
fn date(at: Timestamp) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S.000Z").to_string()
}

fn images(now: Timestamp) -> Vec<Image> {
    let image = |number: usize, name: &str, instance: usize, hours: i64, snapshot: usize| {
        let size = if INSTANCES[instance].name == "shop-worker" {
            50
        } else {
            30
        };
        Image::builder()
            .image_id(id("ami", number))
            .name(name)
            .state(ImageState::Available)
            .architecture(ArchitectureValues::Arm64)
            .platform_details("Linux/UNIX")
            .virtualization_type(VirtualizationType::Hvm)
            .root_device_name("/dev/xvda")
            .root_device_type(DeviceType::Ebs)
            .public(false)
            .creation_date(date(now - SignedDuration::from_hours(hours)))
            .source_instance_id(INSTANCES[instance].id)
            .owner_id(ACCOUNT)
            .block_device_mappings(
                BlockDeviceMapping::builder()
                    .device_name("/dev/xvda")
                    .ebs(
                        EbsBlockDevice::builder()
                            .snapshot_id(id("snap", snapshot))
                            .volume_size(size)
                            .volume_type(VolumeType::Gp3)
                            .encrypted(true)
                            .build(),
                    )
                    .build(),
            )
    };
    vec![
        image(2, "shop-worker-base", 2, 1, 4)
            .state(ImageState::Pending)
            .build(),
        image(1, "shop-web-base", 0, 24 * 20, 1)
            .description("The web servers after the upgrade")
            .build(),
        image(3, "bastion-base", 3, 24 * 160, 5)
            .deprecation_time(date(now - SignedDuration::from_hours(24 * 30)))
            .build(),
    ]
}

fn key_pairs(now: Timestamp) -> Vec<KeyPairInfo> {
    vec![
        KeyPairInfo::builder()
            .key_pair_id(id("key", 1))
            .key_name("shop-deploy")
            .key_type(KeyType::Ed25519)
            .key_fingerprint("d3m0Zk5uWq1xTn8Lr2Vc7Yb4Hs9Jg6Fp3Ma0Ke5Ui8o=")
            .public_key("ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAID3M0d3m0D3M0d3m0D3M0d3m0D3M0d3m0D3M0d3m0D3M shop-deploy")
            .create_time(time(now - SignedDuration::from_hours(24 * 400)))
            .build(),
        KeyPairInfo::builder()
            .key_pair_id(id("key", 2))
            .key_name("bastion")
            .key_type(KeyType::Rsa)
            .key_fingerprint("d3:00:1f:51:ae:28:bf:89:e9:d8:1f:25:5d:37:2d:7d:b8:ca:9f:f5")
            .create_time(time(now - SignedDuration::from_hours(24 * 160)))
            .build(),
    ]
}

fn launch_templates(now: Timestamp) -> Vec<LaunchTemplate> {
    [
        (1, "shop-web", 3, 5, 24 * 200, "user/alice"),
        (2, "shop-worker", 1, 1, 24 * 12, "user/deploy-bot"),
    ]
    .into_iter()
    .map(|(number, name, default, latest, hours, by)| {
        LaunchTemplate::builder()
            .launch_template_id(id("lt", number))
            .launch_template_name(name)
            .default_version_number(default)
            .latest_version_number(latest)
            .create_time(time(now - SignedDuration::from_hours(hours)))
            .created_by(format!("arn:aws:iam::{ACCOUNT}:{by}"))
            .build()
    })
    .collect()
}

/// What the default version of a launch template of the demo starts.
fn launch_settings(template: &LaunchTemplate) -> ResponseLaunchTemplateData {
    let worker = template.launch_template_name() == Some("shop-worker");
    let instance = &INSTANCES[if worker { 2 } else { 0 }];
    ResponseLaunchTemplateData::builder()
        .image_id(id("ami", if worker { 2 } else { 1 }))
        .instance_type(InstanceType::from(instance.kind))
        .key_name("shop-deploy")
        .set_security_group_ids(Some(
            instance
                .groups
                .iter()
                .map(|group| (*group).to_owned())
                .collect(),
        ))
        .iam_instance_profile(
            LaunchTemplateIamInstanceProfileSpecification::builder()
                .name("shop-ec2-ssm")
                .build(),
        )
        .metadata_options(
            LaunchTemplateInstanceMetadataOptions::builder()
                .http_tokens(LaunchTemplateHttpTokensState::Required)
                .build(),
        )
        .user_data("IyEvYmluL3NoCnN5c3RlbWN0bCBzdGFydCBkb2NrZXIK")
        .build()
}

/// Whether something of `vpc` belongs into a list of `scope`.
fn within(scope: &Scope, vpc: Option<&str>) -> bool {
    match scope {
        Scope::Vpc(wanted) => vpc == Some(wanted.as_str()),
        _ => true,
    }
}

/// Whether the demo's instances and security groups, all in one VPC, belong into a list of `scope`.
pub(super) fn has_instances(scope: &Scope) -> bool {
    within(scope, Some(SHOP))
}

/// The items of a list this module has the data of; `None` for the other lists.
pub(super) fn list(kind: Kind, scope: &Scope, now: Timestamp) -> Option<Vec<Item>> {
    Some(match (kind, scope) {
        (Kind::Vpcs, _) => vpcs().iter().map(vpc::vpc_item).collect(),
        (Kind::Subnets, _) => {
            let tables = route_tables();
            subnets()
                .iter()
                .filter(|subnet| within(scope, subnet.vpc_id()))
                .map(|subnet| vpc::subnet_item(subnet, &tables))
                .collect()
        }
        (Kind::RouteTables, _) => route_tables()
            .iter()
            .filter(|table| within(scope, table.vpc_id()))
            .map(vpc::route_table_item)
            .collect(),
        (Kind::Routes, Scope::RouteTable(table)) => route_tables()
            .iter()
            .find(|candidate| candidate.route_table_id() == Some(table.as_str()))?
            .routes()
            .iter()
            .map(vpc::route_item)
            .collect(),
        (Kind::InternetGateways, _) => internet_gateways()
            .iter()
            .filter(|gateway| {
                // a detached one is in no VPC
                let attachment = gateway.attachments().first();
                within(scope, attachment.and_then(|attachment| attachment.vpc_id()))
            })
            .map(vpc::internet_gateway_item)
            .collect(),
        (Kind::NatGateways, _) => nat_gateways(now)
            .iter()
            .filter(|gateway| within(scope, gateway.vpc_id()))
            .map(vpc::nat_gateway_item)
            .collect(),
        (Kind::VpcEndpoints, _) => endpoints(now)
            .iter()
            .filter(|endpoint| within(scope, endpoint.vpc_id()))
            .map(vpc::endpoint_item)
            .collect(),
        (Kind::NetworkAcls, _) => network_acls()
            .iter()
            .filter(|acl| within(scope, acl.vpc_id()))
            .map(vpc::network_acl_item)
            .collect(),
        (Kind::NetworkAclRules, Scope::NetworkAcl(acl)) => vpc::in_order(
            network_acls()
                .iter()
                .find(|candidate| candidate.network_acl_id() == Some(acl.as_str()))?
                .entries(),
        )
        .into_iter()
        .map(vpc::acl_rule_item)
        .collect(),
        (Kind::NetworkInterfaces, _) => network_interfaces()
            .iter()
            .filter(|interface| match scope {
                Scope::Subnet(subnet) => interface.subnet_id() == Some(subnet.as_str()),
                _ => within(scope, interface.vpc_id()),
            })
            .map(vpc::network_interface_item)
            .collect(),
        (Kind::PeeringConnections, _) => peering_connections()
            .iter()
            .filter(|connection| {
                let side = |info: Option<&VpcPeeringConnectionVpcInfo>| {
                    within(scope, info.and_then(|info| info.vpc_id()))
                };
                side(connection.requester_vpc_info()) || side(connection.accepter_vpc_info())
            })
            .map(vpc::peering_item)
            .collect(),
        (Kind::Ec2Snapshots, _) => ec2::snapshot_items(&snapshots(now)),
        (Kind::Ec2Images, _) => ec2::image_items(&images(now)),
        (Kind::Ec2KeyPairs, _) => key_pairs(now).iter().map(ec2::key_pair_item).collect(),
        (Kind::Ec2LaunchTemplates, _) => launch_templates(now)
            .iter()
            .map(ec2::launch_template_item)
            .collect(),
        _ => return None,
    })
}

/// The details of an item of [`list`], as the real ones are made; `None` for the other kinds.
pub(super) fn details(kind: Kind, item: &Item, now: Timestamp) -> Option<Vec<Section>> {
    let id = Some(item.id.as_str());
    Some(match kind {
        // the DNS settings every VPC starts with
        Kind::Vpcs => vpc::vpc_details(
            vpcs().iter().find(|vpc| vpc.vpc_id() == id)?,
            Some(true),
            Some(true),
        ),
        Kind::Subnets => vpc::subnet_details(
            subnets().iter().find(|subnet| subnet.subnet_id() == id)?,
            &route_tables(),
        ),
        Kind::RouteTables => vpc::route_table_details(
            route_tables()
                .iter()
                .find(|table| table.route_table_id() == id)?,
        ),
        Kind::InternetGateways => vpc::internet_gateway_details(
            internet_gateways()
                .iter()
                .find(|gateway| gateway.internet_gateway_id() == id)?,
        ),
        Kind::NatGateways => vpc::nat_gateway_details(
            nat_gateways(now)
                .iter()
                .find(|gateway| gateway.nat_gateway_id() == id)?,
        ),
        Kind::VpcEndpoints => vpc::endpoint_details(
            endpoints(now)
                .iter()
                .find(|endpoint| endpoint.vpc_endpoint_id() == id)?,
        ),
        Kind::NetworkAcls => vpc::network_acl_details(
            network_acls()
                .iter()
                .find(|acl| acl.network_acl_id() == id)?,
        ),
        Kind::NetworkInterfaces => vpc::network_interface_details(
            network_interfaces()
                .iter()
                .find(|interface| interface.network_interface_id() == id)?,
        ),
        Kind::PeeringConnections => vpc::peering_details(
            peering_connections()
                .iter()
                .find(|connection| connection.vpc_peering_connection_id() == id)?,
        ),
        Kind::Ec2Snapshots => ec2::snapshot_details(
            snapshots(now)
                .iter()
                .find(|snapshot| snapshot.snapshot_id() == id)?,
        ),
        Kind::Ec2Images => {
            ec2::image_details(images(now).iter().find(|image| image.image_id() == id)?)
        }
        Kind::Ec2KeyPairs => {
            ec2::key_pair_details(key_pairs(now).iter().find(|key| key.key_pair_id() == id)?)
        }
        Kind::Ec2LaunchTemplates => {
            let templates = launch_templates(now);
            let template = templates
                .iter()
                .find(|template| template.launch_template_id() == id)?;
            ec2::launch_template_details(template, Some(&launch_settings(template)))
        }
        _ => return None,
    })
}
