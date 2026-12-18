//! The AWS CLI commands that do what cloudeck does: the `aws …` line for every list, resource and action. cloudeck
//! reads with the SDK, so most of them are equivalents and not recordings; the raw JSON, shells and the kubeconfig
//! really run them. A new kind of resource gets its commands here.

use std::{collections::BTreeMap, path::Path};

use jiff::Timestamp;
use serde_json::{Value, json};

use crate::{
    catalog::{self, RecordId},
    host,
    model::{LogSource, Shell, Target},
    resource::{Action, ActionSpec, Item, Kind, Scope},
    services::{
        cloudfront, costs,
        ec2::{self, Rule},
        rds, route53, s3, ssm,
    },
};

/// A call of `aws`: what follows the program's name, without profile, region and output format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub args: Vec<String>,
    /// What to know before running it: what it costs, or what cloudeck looks up first.
    pub note: Option<String>,
}

impl Command {
    /// The line for a shell: `aws`, the arguments, then the profile and region it runs with.
    pub fn line(&self, target: &Target) -> String {
        line(&with_target(&self.args, target))
    }

    fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    fn extend<S: Into<String>>(mut self, args: impl IntoIterator<Item = S>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// `name value`, unless the value is empty.
    fn option(self, name: &str, value: &str) -> Self {
        if value.is_empty() {
            self
        } else {
            self.extend([name, value])
        }
    }

    fn note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }
}

fn aws<const N: usize>(args: [&str; N]) -> Command {
    Command {
        args: args.map(ToOwned::to_owned).into(),
        note: None,
    }
}

/// `args` followed by the profile and region to run them with, as `aws` takes them.
pub fn with_target(args: &[String], target: &Target) -> Vec<String> {
    let mut args = args.to_vec();
    args.extend([
        "--profile".into(),
        target.profile.clone(),
        "--region".into(),
        target.region.clone(),
    ]);
    args
}

/// `aws` and its arguments as one line for a shell.
pub fn line(args: &[String]) -> String {
    std::iter::once("aws".to_owned())
        .chain(args.iter().map(|arg| quote(arg)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// An argument as a POSIX shell takes it: as it is where that is harmless, else in single quotes.
pub fn quote(arg: &str) -> String {
    let harmless = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_=+:,./@%".contains(c));
    if harmless {
        arg.to_owned()
    } else {
        format!("'{}'", arg.replace('\'', r"'\''"))
    }
}

/// Stands for a value that is not known yet: not typed, secret, or looked up by cloudeck when the action runs. The
/// angle brackets get it quoted, so a pasted line cannot redirect a file by accident.
fn placeholder(what: &str) -> String {
    format!("<{what}>")
}

/// Stands for a secret value. The AWS CLI reads `file://` arguments from that file, so a line pasted as it is fails
/// instead of storing the placeholder.
const SECRET_FILE: &str = "file://<file with the new value>";

const PAID: &str = "Cost Explorer charges 1 cent for every request";

/// The command that lists what the list of `kind` in `scope` shows. Paging is left to the CLI, which reads every
/// page. `now` decides the months of the cost lists.
pub fn list(kind: Kind, scope: &Scope, now: Timestamp) -> Option<Command> {
    Some(match (kind, scope) {
        (Kind::Ec2Instances, _) => within(aws(["ec2", "describe-instances"]), "vpc-id", scope),
        (Kind::Ec2Volumes, _) => aws(["ec2", "describe-volumes"]),
        (Kind::Ec2Addresses, _) => aws(["ec2", "describe-addresses"]),
        (Kind::Ec2SecurityGroups, Scope::SecurityGroups(ids)) => {
            aws(["ec2", "describe-security-groups", "--group-ids"]).extend(ids)
        }
        (Kind::Ec2SecurityGroups, _) => {
            within(aws(["ec2", "describe-security-groups"]), "vpc-id", scope)
        }
        (Kind::Ec2Snapshots, _) => aws(["ec2", "describe-snapshots", "--owner-ids", "self"]),
        (Kind::Ec2Images, _) => aws(["ec2", "describe-images", "--owners", "self"]),
        (Kind::Ec2KeyPairs, _) => aws(["ec2", "describe-key-pairs"]),
        (Kind::Ec2LaunchTemplates, _) => aws(["ec2", "describe-launch-templates"]),
        (Kind::Vpcs, _) => aws(["ec2", "describe-vpcs"]),
        (Kind::Subnets, _) => {
            within(aws(["ec2", "describe-subnets"]), "vpc-id", scope).note(format!(
                "public, private or isolated is where the route table sends 0.0.0.0/0: {}",
                line(&within(aws(["ec2", "describe-route-tables"]), "vpc-id", scope).args)
            ))
        }
        (Kind::RouteTables, _) => within(aws(["ec2", "describe-route-tables"]), "vpc-id", scope),
        (Kind::Routes, Scope::RouteTable(table)) => aws([
            "ec2",
            "describe-route-tables",
            "--route-table-ids",
            table,
            "--query",
            "RouteTables[0].Routes",
        ]),
        (Kind::InternetGateways, _) => within(
            aws(["ec2", "describe-internet-gateways"]),
            "attachment.vpc-id",
            scope,
        ),
        (Kind::NatGateways, _) => within(aws(["ec2", "describe-nat-gateways"]), "vpc-id", scope),
        (Kind::VpcEndpoints, _) => within(aws(["ec2", "describe-vpc-endpoints"]), "vpc-id", scope),
        (Kind::NetworkAcls, _) => within(aws(["ec2", "describe-network-acls"]), "vpc-id", scope),
        (Kind::NetworkAclRules, Scope::NetworkAcl(acl)) => aws([
            "ec2",
            "describe-network-acls",
            "--network-acl-ids",
            acl,
            "--query",
            "NetworkAcls[0].Entries",
        ]),
        (Kind::NetworkInterfaces, Scope::Subnet(subnet)) => {
            aws(["ec2", "describe-network-interfaces", "--filters"])
                .arg(format!("Name=subnet-id,Values={subnet}"))
        }
        (Kind::NetworkInterfaces, _) => {
            within(aws(["ec2", "describe-network-interfaces"]), "vpc-id", scope)
        }
        // a VPC is on one side of a connection or on the other
        (Kind::PeeringConnections, Scope::Vpc(vpc)) => {
            let side = |side: &str| {
                aws(["ec2", "describe-vpc-peering-connections", "--filters"])
                    .arg(format!("Name={side}-vpc-info.vpc-id,Values={vpc}"))
            };
            side("requester").note(format!(
                "and those it accepted: {}",
                line(&side("accepter").args)
            ))
        }
        (Kind::PeeringConnections, _) => aws(["ec2", "describe-vpc-peering-connections"]),
        (Kind::Ec2SecurityGroupRules, Scope::SecurityGroup(group)) => {
            aws(["ec2", "describe-security-group-rules", "--filters"])
                .arg(format!("Name=group-id,Values={group}"))
        }
        (Kind::Ec2Containers, Scope::Instance(instance)) => {
            run_script(instance, host::CONTAINERS_SCRIPT, host::CONTAINERS_COMMENT)
        }
        (Kind::S3Buckets, _) => aws(["s3api", "list-buckets"]),
        (Kind::S3Objects, Scope::Folder { bucket, prefix, .. }) => {
            aws(["s3api", "list-objects-v2", "--bucket", bucket])
                .option("--prefix", prefix)
                .extend(["--delimiter", "/"])
        }
        (Kind::S3Versions, Scope::Object { bucket, key, .. }) => aws([
            "s3api",
            "list-object-versions",
            "--bucket",
            bucket,
            "--prefix",
            key,
        ]),
        (Kind::LambdaFunctions, _) => aws(["lambda", "list-functions"]),
        (Kind::LambdaVersions, Scope::Function(function)) => aws([
            "lambda",
            "list-versions-by-function",
            "--function-name",
            function,
        ]),
        (Kind::LogGroups, _) => aws(["logs", "describe-log-groups"]),
        (Kind::LogStreams, Scope::LogGroup(group)) => aws([
            "logs",
            "describe-log-streams",
            "--log-group-name",
            group,
            "--order-by",
            "LastEventTime",
            "--descending",
        ]),
        (Kind::EcrRepositories, _) => aws(["ecr", "describe-repositories"]),
        (Kind::EcrImages, Scope::Repository(repository)) => {
            aws(["ecr", "describe-images", "--repository-name", repository])
        }
        (Kind::SsmParameters, _) => aws(["ssm", "describe-parameters"]),
        (Kind::SsmDocuments, _) => aws([
            "ssm",
            "list-documents",
            "--filters",
            "Key=Owner,Values=Self",
        ]),
        (Kind::SsmCommands, _) => aws(["ssm", "list-command-invocations"]),
        (Kind::IamUsers, _) => aws(["iam", "list-users"]),
        (Kind::IamRoles, _) => aws(["iam", "list-roles"]),
        (Kind::IamPolicies, _) => aws(["iam", "list-policies", "--scope", "Local"]),
        (Kind::IamAttachedPolicies, Scope::IamUser(user)) => {
            aws(["iam", "list-attached-user-policies", "--user-name", user]).note(format!(
                "the inline ones: {}",
                line(&aws(["iam", "list-user-policies", "--user-name", user]).args)
            ))
        }
        (Kind::IamAttachedPolicies, Scope::IamRole(role)) => {
            aws(["iam", "list-attached-role-policies", "--role-name", role]).note(format!(
                "the inline ones: {}",
                line(&aws(["iam", "list-role-policies", "--role-name", role]).args)
            ))
        }
        (Kind::IamAccessKeys, Scope::IamUser(user)) => {
            aws(["iam", "list-access-keys", "--user-name", user])
        }
        (Kind::RdsInstances, _) => aws(["rds", "describe-db-instances"]),
        (Kind::RdsSnapshots, Scope::Database(database)) => aws([
            "rds",
            "describe-db-snapshots",
            "--db-instance-identifier",
            database,
        ]),
        (Kind::EcsClusters, _) => aws(["ecs", "list-clusters"]),
        (Kind::EcsServices, Scope::Cluster(cluster)) => {
            aws(["ecs", "list-services", "--cluster", cluster])
        }
        (Kind::EcsTasks, Scope::Service { cluster, service }) => aws([
            "ecs",
            "list-tasks",
            "--cluster",
            cluster,
            "--service-name",
            service,
        ])
        .note("the stopped ones: the same with --desired-status STOPPED"),
        (Kind::Route53Zones, _) => aws(["route53", "list-hosted-zones"]),
        (Kind::Route53Records, Scope::Zone(zone)) => aws([
            "route53",
            "list-resource-record-sets",
            "--hosted-zone-id",
            zone,
        ]),
        (Kind::BackupVaults, _) => aws(["backup", "list-backup-vaults"]),
        (Kind::BackupRecoveryPoints, Scope::Vault(vault)) => aws([
            "backup",
            "list-recovery-points-by-backup-vault",
            "--backup-vault-name",
            vault,
        ]),
        (Kind::BackupJobs, _) => aws(["backup", "list-backup-jobs"]),
        (Kind::DynamoTables, _) => aws(["dynamodb", "list-tables"]),
        // without a limit the CLI would scan the whole table
        (Kind::DynamoItems, Scope::Table(table)) => aws([
            "dynamodb",
            "scan",
            "--table-name",
            table,
            "--max-items",
            "50",
        ])
        .note("a scan uses read capacity"),
        (Kind::SqsQueues, _) => aws(["sqs", "list-queues"]),
        (Kind::SnsTopics, _) => aws(["sns", "list-topics"]),
        (Kind::SnsSubscriptions, Scope::Topic(topic)) => {
            aws(["sns", "list-subscriptions-by-topic", "--topic-arn", topic])
        }
        (Kind::EksClusters, _) => aws(["eks", "list-clusters"]),
        (Kind::EksNodeGroups, Scope::EksCluster(cluster)) => {
            aws(["eks", "list-nodegroups", "--cluster-name", cluster])
        }
        (Kind::LoadBalancers, _) => aws(["elbv2", "describe-load-balancers"]),
        (Kind::TargetGroups, Scope::LoadBalancer(arn)) => aws([
            "elbv2",
            "describe-target-groups",
            "--load-balancer-arn",
            arn,
        ]),
        (Kind::Targets, Scope::TargetGroup(arn)) => {
            aws(["elbv2", "describe-target-health", "--target-group-arn", arn])
        }
        (Kind::Secrets, _) => aws(["secretsmanager", "list-secrets"]),
        (Kind::Distributions, _) => aws(["cloudfront", "list-distributions"]),
        (Kind::Invalidations, Scope::Distribution(distribution)) => aws([
            "cloudfront",
            "list-invalidations",
            "--distribution-id",
            distribution,
        ]),
        (Kind::CostTags, _) => {
            aws(["ce", "list-cost-allocation-tags", "--status", "Active"]).note(PAID)
        }
        (Kind::CostMonths | Kind::CostServices | Kind::CostTagValues, _) => {
            cost_and_usage(&costs::query(kind, scope, costs::today(now)).ok()?)
        }
        (Kind::TagKeys, _) => aws(["resourcegroupstaggingapi", "get-tag-keys"]),
        (Kind::TagValues, Scope::TagKey(key)) => {
            aws(["resourcegroupstaggingapi", "get-tag-values", "--key", key])
        }
        (Kind::TaggedResources, Scope::Tag { key, value }) => {
            aws(["resourcegroupstaggingapi", "get-resources", "--tag-filters"])
                .arg(tag_filter(key, value.as_deref()))
        }
        _ => return None,
    })
}

/// `command` for what is in the VPC of `scope` only, with the filter the operation has for it; for everything
/// else as it is.
fn within(command: Command, filter: &str, scope: &Scope) -> Command {
    let Scope::Vpc(vpc) = scope else {
        return command;
    };
    // `describe-nat-gateways` alone calls the option `--filter`
    let option = match command.args.get(1).map(String::as_str) {
        Some("describe-nat-gateways") => "--filter",
        _ => "--filters",
    };
    command
        .arg(option)
        .arg(format!("Name={filter},Values={vpc}"))
}

/// Shown, never run by cloudeck: every call costs a cent.
fn cost_and_usage(query: &costs::Query) -> Command {
    let mut command = aws(["ce", "get-cost-and-usage", "--time-period"])
        .arg(format!("Start={},End={}", query.start, query.end))
        .extend(["--granularity", "MONTHLY", "--metrics", costs::METRIC]);
    command = match &query.group {
        Some(costs::Group::Service) => command.extend(["--group-by", "Type=DIMENSION,Key=SERVICE"]),
        Some(costs::Group::Tag(key)) if is_plain(key) => {
            command.arg("--group-by").arg(format!("Type=TAG,Key={key}"))
        }
        Some(costs::Group::Tag(key)) => command
            .arg("--group-by")
            .arg(json!([{ "Type": "TAG", "Key": key }]).to_string()),
        None => command,
    };
    if let Some((key, value)) = &query.tag {
        command = command
            .arg("--filter")
            .arg(json!({ "Tags": { "Key": key, "Values": [value] } }).to_string());
    }
    command.note(PAID)
}

/// Whether the CLI's shorthand (`Key=a,Values=b`) takes `text` as it is.
fn is_plain(text: &str) -> bool {
    !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_.:/@".contains(c))
}

/// A tag filter in the CLI's shorthand, or as JSON where the shorthand would split the key or the value.
fn tag_filter(key: &str, value: Option<&str>) -> String {
    match value {
        Some(value) if is_plain(key) && is_plain(value) => format!("Key={key},Values={value}"),
        None if is_plain(key) => format!("Key={key}"),
        Some(value) => json!([{ "Key": key, "Values": [value] }]).to_string(),
        None => json!([{ "Key": key }]).to_string(),
    }
}

/// `AWS-RunShellScript` with `script` on an instance, as cloudeck sends it.
fn run_script(instance: &str, script: &str, comment: &str) -> Command {
    let parameters = json!({
        "commands": [script],
        "executionTimeout": [host::SCRIPT_SECONDS.to_string()],
    });
    aws([
        "ssm",
        "send-command",
        "--document-name",
        "AWS-RunShellScript",
        "--instance-ids",
        instance,
        "--parameters",
    ])
    .arg(parameters.to_string())
    .extend(["--comment", comment, "--timeout-seconds"])
    .arg(host::DELIVERY_SECONDS.to_string())
    .note(format!(
        "its output: {}",
        line(
            &aws(["ssm", "get-command-invocation", "--command-id"])
                .arg(placeholder("command ID"))
                .extend(["--instance-id", instance])
                .args
        )
    ))
}

/// The command that prints the resource's raw JSON; cloudeck runs it for `J`.
pub fn resource(kind: Kind, scope: &Scope, item: &Item) -> Option<Command> {
    let args: Vec<&str> = match (kind, scope) {
        (Kind::Ec2Instances, _) => vec!["ec2", "describe-instances", "--instance-ids", &item.id],
        (Kind::Ec2Volumes, _) => vec!["ec2", "describe-volumes", "--volume-ids", &item.id],
        (Kind::Ec2Addresses, _) => vec!["ec2", "describe-addresses", "--allocation-ids", &item.id],
        (Kind::Ec2SecurityGroups, _) => {
            vec!["ec2", "describe-security-groups", "--group-ids", &item.id]
        }
        (Kind::Ec2SecurityGroupRules, _) => {
            vec![
                "ec2",
                "describe-security-group-rules",
                "--security-group-rule-ids",
                &item.id,
            ]
        }
        (Kind::Ec2Snapshots, _) => vec!["ec2", "describe-snapshots", "--snapshot-ids", &item.id],
        (Kind::Ec2Images, _) => vec!["ec2", "describe-images", "--image-ids", &item.id],
        (Kind::Ec2KeyPairs, _) => vec!["ec2", "describe-key-pairs", "--key-pair-ids", &item.id],
        (Kind::Ec2LaunchTemplates, _) => {
            let template = aws([
                "ec2",
                "describe-launch-templates",
                "--launch-template-ids",
                &item.id,
            ]);
            let version = aws([
                "ec2",
                "describe-launch-template-versions",
                "--launch-template-id",
                &item.id,
                "--versions",
                ec2::DEFAULT_VERSION,
            ]);
            return Some(template.note(format!(
                "what its default version starts: {}",
                line(&version.args)
            )));
        }
        (Kind::Vpcs, _) => {
            let attribute = aws([
                "ec2",
                "describe-vpc-attribute",
                "--vpc-id",
                &item.id,
                "--attribute",
                "enableDnsSupport",
            ]);
            return Some(
                aws(["ec2", "describe-vpcs", "--vpc-ids", &item.id]).note(format!(
                    "its DNS settings: {}, and the same with enableDnsHostnames",
                    line(&attribute.args)
                )),
            );
        }
        (Kind::Subnets, _) => {
            let table = aws(["ec2", "describe-route-tables", "--filters"])
                .arg(format!("Name=association.subnet-id,Values={}", item.id));
            return Some(
                aws(["ec2", "describe-subnets", "--subnet-ids", &item.id]).note(format!(
                    "its route table, or without one the main table of its VPC: {}",
                    line(&table.args)
                )),
            );
        }
        (Kind::RouteTables, _) => vec![
            "ec2",
            "describe-route-tables",
            "--route-table-ids",
            &item.id,
        ],
        (Kind::Routes, Scope::RouteTable(table)) => {
            // a route is known by where it leads: a prefix list, or an IPv6 or IPv4 range
            let destination = if item.id.starts_with("pl-") {
                "DestinationPrefixListId"
            } else if item.id.contains(':') {
                "DestinationIpv6CidrBlock"
            } else {
                "DestinationCidrBlock"
            };
            return Some(
                aws([
                    "ec2",
                    "describe-route-tables",
                    "--route-table-ids",
                    table,
                    "--query",
                ])
                .arg(format!(
                    "RouteTables[0].Routes[?{destination}==`{}`] | [0]",
                    json!(item.id)
                )),
            );
        }
        (Kind::InternetGateways, _) => vec![
            "ec2",
            "describe-internet-gateways",
            "--internet-gateway-ids",
            &item.id,
        ],
        (Kind::NatGateways, _) => vec![
            "ec2",
            "describe-nat-gateways",
            "--nat-gateway-ids",
            &item.id,
        ],
        (Kind::VpcEndpoints, _) => vec![
            "ec2",
            "describe-vpc-endpoints",
            "--vpc-endpoint-ids",
            &item.id,
        ],
        (Kind::NetworkAcls, _) => vec![
            "ec2",
            "describe-network-acls",
            "--network-acl-ids",
            &item.id,
        ],
        (Kind::NetworkAclRules, Scope::NetworkAcl(acl)) => {
            // the ID is the direction and the number: `in 100`
            let (direction, number) = item.id.split_once(' ')?;
            let number: i32 = number.parse().ok()?;
            return Some(
                aws([
                    "ec2",
                    "describe-network-acls",
                    "--network-acl-ids",
                    acl,
                    "--query",
                ])
                .arg(format!(
                    "NetworkAcls[0].Entries[?RuleNumber==`{number}` && Egress==`{}`] | [0]",
                    direction == "out"
                )),
            );
        }
        (Kind::NetworkInterfaces, _) => vec![
            "ec2",
            "describe-network-interfaces",
            "--network-interface-ids",
            &item.id,
        ],
        (Kind::PeeringConnections, _) => vec![
            "ec2",
            "describe-vpc-peering-connections",
            "--vpc-peering-connection-ids",
            &item.id,
        ],
        (Kind::S3Buckets, _) => vec!["s3api", "get-bucket-location", "--bucket", &item.id],
        (Kind::S3Objects, Scope::Folder { bucket, .. }) if !item.id.ends_with('/') => {
            vec![
                "s3api",
                "head-object",
                "--bucket",
                bucket,
                "--key",
                &item.id,
            ]
        }
        (Kind::S3Versions, Scope::Object { bucket, key, .. }) => vec![
            "s3api",
            "head-object",
            "--bucket",
            bucket,
            "--key",
            key,
            "--version-id",
            &item.id,
        ],
        (Kind::LambdaFunctions, _) => vec![
            "lambda",
            "get-function-configuration",
            "--function-name",
            &item.id,
        ],
        (Kind::LambdaVersions, Scope::Function(function)) => vec![
            "lambda",
            "get-function-configuration",
            "--function-name",
            function,
            "--qualifier",
            &item.id,
        ],
        (Kind::LogGroups, _) => vec![
            "logs",
            "describe-log-groups",
            "--log-group-name-prefix",
            &item.id,
        ],
        (Kind::LogStreams, Scope::LogGroup(group)) => vec![
            "logs",
            "describe-log-streams",
            "--log-group-name",
            group,
            "--log-stream-name-prefix",
            &item.id,
        ],
        (Kind::EcrRepositories, _) => vec![
            "ecr",
            "describe-repositories",
            "--repository-names",
            &item.id,
        ],
        (Kind::EcrImages, Scope::Repository(repository)) => {
            return Some(
                aws([
                    "ecr",
                    "describe-images",
                    "--repository-name",
                    repository,
                    "--image-ids",
                ])
                .arg(format!("imageDigest={}", item.id)),
            );
        }
        // without decryption: a SecureString shows as cipher text
        (Kind::SsmParameters, _) => vec!["ssm", "get-parameter", "--name", &item.id],
        (Kind::SsmDocuments, _) => vec!["ssm", "describe-document", "--name", &item.id],
        (Kind::SsmCommands, _) => vec![
            "ssm",
            "get-command-invocation",
            "--command-id",
            &item.id,
            "--instance-id",
            item.state.as_deref()?,
        ],
        (Kind::IamUsers, _) => vec!["iam", "get-user", "--user-name", &item.id],
        (Kind::IamRoles, _) => vec!["iam", "get-role", "--role-name", &item.id],
        (Kind::IamPolicies, _) => vec!["iam", "get-policy", "--policy-arn", &item.id],
        (Kind::IamAttachedPolicies, Scope::IamUser(user))
            if item.state.as_deref() == Some("inline") =>
        {
            vec![
                "iam",
                "get-user-policy",
                "--user-name",
                user,
                "--policy-name",
                &item.id,
            ]
        }
        (Kind::IamAttachedPolicies, Scope::IamRole(role))
            if item.state.as_deref() == Some("inline") =>
        {
            vec![
                "iam",
                "get-role-policy",
                "--role-name",
                role,
                "--policy-name",
                &item.id,
            ]
        }
        (Kind::IamAttachedPolicies, _) => vec!["iam", "get-policy", "--policy-arn", &item.id],
        (Kind::IamAccessKeys, _) => vec![
            "iam",
            "get-access-key-last-used",
            "--access-key-id",
            &item.id,
        ],
        (Kind::RdsInstances, _) => vec![
            "rds",
            "describe-db-instances",
            "--db-instance-identifier",
            &item.id,
        ],
        (Kind::RdsSnapshots, _) => vec![
            "rds",
            "describe-db-snapshots",
            "--db-snapshot-identifier",
            &item.id,
        ],
        (Kind::EcsClusters, _) => vec![
            "ecs",
            "describe-clusters",
            "--include",
            "SETTINGS",
            "STATISTICS",
            "TAGS",
            "--clusters",
            &item.id,
        ],
        (Kind::EcsServices, Scope::Cluster(cluster)) => vec![
            "ecs",
            "describe-services",
            "--cluster",
            cluster,
            "--services",
            &item.id,
        ],
        (Kind::EcsTasks, Scope::Service { cluster, .. }) => vec![
            "ecs",
            "describe-tasks",
            "--cluster",
            cluster,
            "--tasks",
            &item.id,
        ],
        (Kind::Route53Zones, _) => vec!["route53", "get-hosted-zone", "--id", &item.id],
        (Kind::Route53Records, Scope::Zone(zone)) => {
            let record = RecordId::parse(&item.id);
            let mut args = vec![
                "route53",
                "list-resource-record-sets",
                "--hosted-zone-id",
                zone,
                "--start-record-name",
                record.name,
                "--start-record-type",
                record.kind,
                "--max-items",
                "1",
            ];
            if let Some(set) = record.set {
                args.extend(["--start-record-identifier", set]);
            }
            args
        }
        (Kind::BackupVaults, _) => vec![
            "backup",
            "describe-backup-vault",
            "--backup-vault-name",
            &item.id,
        ],
        (Kind::BackupRecoveryPoints, Scope::Vault(vault)) => vec![
            "backup",
            "describe-recovery-point",
            "--backup-vault-name",
            vault,
            "--recovery-point-arn",
            &item.id,
        ],
        (Kind::BackupJobs, _) => vec!["backup", "describe-backup-job", "--backup-job-id", &item.id],
        (Kind::DynamoTables, _) => vec!["dynamodb", "describe-table", "--table-name", &item.id],
        // the ID is the item's key in DynamoDB JSON
        (Kind::DynamoItems, Scope::Table(table)) => vec![
            "dynamodb",
            "get-item",
            "--table-name",
            table,
            "--key",
            &item.id,
        ],
        (Kind::SqsQueues, _) => vec![
            "sqs",
            "get-queue-attributes",
            "--attribute-names",
            "All",
            "--queue-url",
            &item.id,
        ],
        (Kind::SnsTopics, _) => vec!["sns", "get-topic-attributes", "--topic-arn", &item.id],
        // a pending subscription has no ARN yet
        (Kind::SnsSubscriptions, _) if item.id.starts_with("arn:") => vec![
            "sns",
            "get-subscription-attributes",
            "--subscription-arn",
            &item.id,
        ],
        (Kind::EksClusters, _) => vec!["eks", "describe-cluster", "--name", &item.id],
        (Kind::EksNodeGroups, Scope::EksCluster(cluster)) => vec![
            "eks",
            "describe-nodegroup",
            "--cluster-name",
            cluster,
            "--nodegroup-name",
            &item.id,
        ],
        (Kind::LoadBalancers, _) => vec![
            "elbv2",
            "describe-load-balancers",
            "--load-balancer-arns",
            &item.id,
        ],
        (Kind::TargetGroups, _) => vec![
            "elbv2",
            "describe-target-groups",
            "--target-group-arns",
            &item.id,
        ],
        (Kind::Targets, Scope::TargetGroup(group)) => {
            // `i-0abc:80` → `Id=i-0abc,Port=80`
            let target = match item.id.rsplit_once(':') {
                Some((id, port)) => format!("Id={id},Port={port}"),
                None => format!("Id={}", item.id),
            };
            return Some(
                aws([
                    "elbv2",
                    "describe-target-health",
                    "--target-group-arn",
                    group,
                    "--targets",
                ])
                .arg(target),
            );
        }
        (Kind::Secrets, _) => vec!["secretsmanager", "describe-secret", "--secret-id", &item.id],
        (Kind::Distributions, _) => vec!["cloudfront", "get-distribution", "--id", &item.id],
        (Kind::Invalidations, Scope::Distribution(distribution)) => vec![
            "cloudfront",
            "get-invalidation",
            "--distribution-id",
            distribution,
            "--id",
            &item.id,
        ],
        (Kind::TaggedResources, _) => vec![
            "resourcegroupstaggingapi",
            "get-resources",
            "--resource-arn-list",
            &item.id,
        ],
        // every Cost Explorer request costs a cent: no raw JSON on a keypress
        _ => return None,
    };
    Some(Command {
        args: args.into_iter().map(ToOwned::to_owned).collect(),
        note: None,
    })
}

/// The call that opens a shell: Session Manager on an instance, or ECS Exec into a container. cloudeck runs it.
pub fn shell(shell: &Shell) -> Command {
    match shell {
        Shell::Instance { id, command } => {
            let session = aws(["ssm", "start-session", "--target", id]);
            match command {
                Some(command) => session
                    .extend([
                        "--document-name",
                        "AWS-StartInteractiveCommand",
                        "--parameters",
                    ])
                    .arg(json!({ "command": [command] }).to_string()),
                None => session,
            }
        }
        Shell::Task {
            cluster,
            task,
            container,
        } => aws([
            "ecs",
            "execute-command",
            "--cluster",
            cluster,
            "--task",
            task,
            "--container",
            container,
            "--interactive",
            "--command",
            "/bin/sh",
        ]),
    }
}

/// Writes the cluster into `~/.kube/config`. cloudeck runs it.
pub fn update_kubeconfig(cluster: &str) -> Command {
    aws(["eks", "update-kubeconfig", "--name", cluster])
}

/// How far back a log view reads at first, in minutes.
const LOG_MINUTES: i64 = 30;

/// Reading a log: the last `minutes` of a log group or stream, only what matches `pattern` (a CloudWatch filter
/// pattern); or the end of a container's log.
pub fn logs(source: &LogSource, minutes: i64, pattern: Option<&str>) -> Option<Command> {
    Some(match source {
        LogSource::CloudWatch { group, stream } => aws(["logs", "tail", group, "--since"])
            .arg(since(minutes))
            .option("--log-stream-names", stream.as_deref().unwrap_or_default())
            .option("--filter-pattern", pattern.unwrap_or_default()),
        LogSource::Container {
            instance,
            container,
        } => run_script(
            instance,
            &host::logs_script(container, None).ok()?,
            host::LOGS_COMMENT,
        ),
    })
}

/// Minutes as `aws logs tail --since` takes them, in the largest unit that divides them: `30m`, `3h`, `1w`.
fn since(minutes: i64) -> String {
    match minutes {
        m if m > 0 && m % 10_080 == 0 => format!("{}w", m / 10_080),
        m if m > 0 && m % 1_440 == 0 => format!("{}d", m / 1_440),
        m if m > 0 && m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{m}m"),
    }
}

/// CloudWatch Live Tail of a log group.
pub fn live_tail(group: &str) -> Command {
    aws(["logs", "start-live-tail", "--log-group-identifiers"])
        .arg(placeholder("ARN of the log group"))
        .note(format!(
            "billed per minute after 1,800 free minutes a month; cloudeck reads the ARN first: {}",
            line(
                &aws([
                    "logs",
                    "describe-log-groups",
                    "--log-group-name-prefix",
                    group
                ])
                .args
            )
        ))
}

/// A change of one simple record for `route53 change-resource-record-sets`.
fn record_change(action: &str, name: &str, kind: &str, ttl: &str, values: &str) -> Value {
    let ttl = ttl
        .parse::<i64>()
        .map_or_else(|_| json!(placeholder("TTL")), |ttl| json!(ttl));
    let mut records: Vec<Value> = route53::parse_values(values)
        .into_iter()
        .map(|value| json!({ "Value": value }))
        .collect();
    if records.is_empty() {
        records.push(json!({ "Value": placeholder("Values") }));
    }
    json!({
        "Comment": "cloudeck",
        "Changes": [{
            "Action": action,
            "ResourceRecordSet": { "Name": name, "Type": kind, "TTL": ttl, "ResourceRecords": records },
        }],
    })
}

/// A path as typed into a form, with `~` as the home folder; a placeholder stays as it is.
fn path(text: &str) -> String {
    if text.starts_with('<') {
        text.to_owned()
    } else {
        s3::expand_home(text).display().to_string()
    }
}

/// The command that does what `spec` does to `item` with `inputs`, one per field of the spec. What is not typed yet,
/// what is secret and what cloudeck looks up or makes up when the action runs shows as `<…>`.
pub fn action(
    kind: Kind,
    scope: &Scope,
    item: &Item,
    spec: &ActionSpec,
    inputs: &[String],
    now: Timestamp,
) -> Option<Command> {
    let id = item.id.as_str();
    let typed = |index: usize| {
        inputs
            .get(index)
            .map(|value| value.trim())
            .unwrap_or_default()
    };
    let field = |index: usize| match spec.fields.get(index) {
        Some(field) if field.secret => SECRET_FILE.to_owned(),
        Some(field) if typed(index).is_empty() => placeholder(field.label),
        _ => typed(index).to_owned(),
    };
    // says where a secret value comes from instead
    let secret = |command: Command| {
        if spec.fields.iter().any(|field| field.secret) {
            command.note("the value comes from a file, so it stays out of the history of the shell")
        } else {
            command
        }
    };
    let fifo = item.state.as_deref() == Some("FIFO");
    Some(match (kind, spec.action) {
        // nothing leaves the computer
        (_, Action::CopyId) => return None,
        (_, Action::Shell | Action::ContainerShell) => {
            shell(&catalog::shell_of(spec.action, scope, item)?)
        }
        (_, Action::Events | Action::ContainerLogs) => logs(
            &catalog::logs_of(spec.action, scope, item)?,
            LOG_MINUTES,
            None,
        )?,
        (_, Action::Containers | Action::AccessKeys | Action::Costs | Action::Open(_)) => {
            let (kind, scope, _) = catalog::list_of(spec.action, kind, scope, item)?;
            list(kind, &scope, now)?
        }
        (Kind::Ec2Instances, Action::Start) => {
            aws(["ec2", "start-instances", "--instance-ids", id])
        }
        (Kind::Ec2Instances, Action::Stop) => aws(["ec2", "stop-instances", "--instance-ids", id]),
        (Kind::Ec2Instances, Action::Reboot) => {
            aws(["ec2", "reboot-instances", "--instance-ids", id])
        }
        (Kind::Ec2Instances, Action::Terminate) => {
            aws(["ec2", "terminate-instances", "--instance-ids", id])
        }
        (Kind::Ec2Volumes, Action::Snapshot) => {
            aws(["ec2", "create-snapshot", "--volume-id", id]).option("--description", typed(0))
        }
        (Kind::Ec2Volumes, Action::DeleteVolume) => {
            aws(["ec2", "delete-volume", "--volume-id", id])
        }
        (Kind::Ec2Addresses, Action::Disassociate) => {
            aws(["ec2", "disassociate-address", "--association-id"])
                .arg(placeholder("association ID"))
                .note(format!(
                    "cloudeck reads the association ID first: {}",
                    line(&aws(["ec2", "describe-addresses", "--allocation-ids", id]).args)
                ))
        }
        (Kind::Ec2Addresses, Action::Release) => {
            aws(["ec2", "release-address", "--allocation-id", id])
        }
        (Kind::Ec2SecurityGroups | Kind::Ec2SecurityGroupRules, Action::AddRule) => {
            let group = match (kind, scope) {
                (Kind::Ec2SecurityGroupRules, Scope::SecurityGroup(group)) => group.as_str(),
                _ => id,
            };
            let rule = Rule::parse(inputs).ok()?;
            let (ranges, cidr) = if rule.peer.starts_with("sg-") {
                ("UserIdGroupPairs", "GroupId")
            } else if rule.peer.contains(':') {
                ("Ipv6Ranges", "CidrIpv6")
            } else {
                ("IpRanges", "CidrIp")
            };
            let mut range = json!({ cidr: rule.peer });
            if let Some(description) = &rule.description {
                range["Description"] = json!(description);
            }
            let permissions = json!([{
                "IpProtocol": rule.protocol,
                "FromPort": rule.from,
                "ToPort": rule.to,
                ranges: [range],
            }]);
            aws([
                "ec2",
                if rule.egress {
                    "authorize-security-group-egress"
                } else {
                    "authorize-security-group-ingress"
                },
                "--group-id",
                group,
                "--ip-permissions",
            ])
            .arg(permissions.to_string())
        }
        (Kind::Ec2SecurityGroupRules, Action::RemoveRule) => {
            let Scope::SecurityGroup(group) = scope else {
                return None;
            };
            aws([
                "ec2",
                if item.state.as_deref() == Some("egress") {
                    "revoke-security-group-egress"
                } else {
                    "revoke-security-group-ingress"
                },
                "--group-id",
                group,
                "--security-group-rule-ids",
                id,
            ])
        }
        (Kind::S3Buckets | Kind::S3Objects | Kind::S3Versions, action) => {
            let (bucket, key, version) = match (kind, scope) {
                (Kind::S3Buckets, _) => (id, "", ""),
                (Kind::S3Objects, Scope::Folder { bucket, .. }) => (bucket.as_str(), id, ""),
                (Kind::S3Versions, Scope::Object { bucket, key, .. }) => {
                    (bucket.as_str(), key.as_str(), id)
                }
                _ => return None,
            };
            let object = |operation: &str| {
                aws(["s3api", operation, "--bucket", bucket, "--key", key])
                    .option("--version-id", version)
            };
            match action {
                Action::Download => object("get-object").arg(path(&field(0))),
                Action::DeleteObject => object("delete-object"),
                Action::Upload => {
                    let file = field(0);
                    let mut target = typed(1).to_owned();
                    // the file keeps its name
                    if target.is_empty() || target.ends_with('/') {
                        target.push_str(&Path::new(&file).file_name()?.to_string_lossy());
                    }
                    aws(["s3api", "put-object", "--bucket", bucket, "--key"])
                        .arg(target)
                        .arg("--body")
                        .arg(path(&file))
                }
                Action::RestoreVersion if !version.is_empty() => aws([
                    "s3api",
                    "copy-object",
                    "--bucket",
                    bucket,
                    "--key",
                    key,
                    "--copy-source",
                ])
                .arg(format!(
                    "{bucket}/{}?versionId={version}",
                    s3::encode_key(key)
                )),
                // `aws s3 presign` knows no versions
                Action::PresignedUrl if version.is_empty() => aws(["s3", "presign"])
                    .arg(format!("s3://{bucket}/{key}"))
                    .arg("--expires-in")
                    .arg(typed(0).parse::<u64>().map_or_else(
                        |_| placeholder("seconds"),
                        |hours| (hours * 3600).to_string(),
                    )),
                _ => return None,
            }
        }
        (Kind::LambdaFunctions | Kind::LambdaVersions, Action::Invoke) => {
            let (function, qualifier) = match (kind, scope) {
                (Kind::LambdaVersions, Scope::Function(function)) => (function.as_str(), id),
                _ => (id, ""),
            };
            aws(["lambda", "invoke", "--function-name", function])
                .option("--qualifier", qualifier)
                .arg("--payload")
                .arg(field(0))
                // the payload as text, the response to the terminal
                .extend([
                    "--cli-binary-format",
                    "raw-in-base64-out",
                    "--log-type",
                    "Tail",
                    "/dev/stdout",
                ])
        }
        (Kind::LogGroups, Action::LiveTail) => live_tail(id),
        (Kind::LogGroups, Action::SetRetention) if typed(0).eq_ignore_ascii_case("never") => {
            aws(["logs", "delete-retention-policy", "--log-group-name", id])
        }
        (Kind::LogGroups, Action::SetRetention) => aws([
            "logs",
            "put-retention-policy",
            "--log-group-name",
            id,
            "--retention-in-days",
        ])
        .arg(field(0)),
        (Kind::LogGroups, Action::DeleteLogGroup) => {
            aws(["logs", "delete-log-group", "--log-group-name", id])
        }
        (Kind::LogStreams, Action::DeleteLogStream) => {
            let Scope::LogGroup(group) = scope else {
                return None;
            };
            aws([
                "logs",
                "delete-log-stream",
                "--log-group-name",
                group,
                "--log-stream-name",
                id,
            ])
        }
        (Kind::EcrImages, action) => {
            let Scope::Repository(repository) = scope else {
                return None;
            };
            let image = format!("imageDigest={id}");
            match action {
                Action::ScanFindings => aws([
                    "ecr",
                    "describe-image-scan-findings",
                    "--repository-name",
                    repository,
                    "--image-id",
                ])
                .arg(image),
                Action::CopyPullCommand => aws([
                    "ecr",
                    "describe-repositories",
                    "--repository-names",
                    repository,
                    "--query",
                    "repositories[0].repositoryUri",
                    "--output",
                    "text",
                ])
                .note("the repository's URI; cloudeck copies docker pull <URI>:<tag>"),
                Action::DeleteImage => aws([
                    "ecr",
                    "batch-delete-image",
                    "--repository-name",
                    repository,
                    "--image-ids",
                ])
                .arg(image),
                _ => return None,
            }
        }
        (Kind::SsmParameters, Action::ShowValue | Action::CopyValue) => {
            aws(["ssm", "get-parameter", "--name", id, "--with-decryption"])
        }
        (Kind::SsmParameters, Action::PutValue) => secret(
            aws(["ssm", "put-parameter", "--name", id, "--value"])
                .arg(field(0))
                .arg("--overwrite"),
        ),
        (Kind::SsmParameters, Action::DeleteParameter) => {
            aws(["ssm", "delete-parameter", "--name", id])
        }
        (Kind::SsmDocuments, Action::RunDocument) => {
            let instances: Vec<&str> = typed(0)
                .split(',')
                .map(str::trim)
                .filter(|instance| !instance.is_empty())
                .collect();
            let command = aws([
                "ssm",
                "send-command",
                "--document-name",
                id,
                "--instance-ids",
            ]);
            let mut command = if instances.is_empty() {
                command.arg(field(0))
            } else {
                command.extend(instances)
            };
            // sorted, so the line is the same every time
            let parameters: BTreeMap<String, Vec<String>> =
                ssm::parse_parameters(typed(1)).ok()?.into_iter().collect();
            if !parameters.is_empty() {
                command = command
                    .arg("--parameters")
                    .arg(serde_json::to_string(&parameters).ok()?);
            }
            command.option("--comment", typed(2))
        }
        (_, Action::AttachPolicy | Action::DetachPolicy) => {
            let (what, name) = match (kind, scope) {
                (Kind::IamUsers, _) => ("user", id),
                (Kind::IamRoles, _) => ("role", id),
                (_, Scope::IamUser(user)) => ("user", user.as_str()),
                (_, Scope::IamRole(role)) => ("role", role.as_str()),
                _ => return None,
            };
            let (verb, policy) = if spec.action == Action::AttachPolicy {
                ("attach", field(0))
            } else {
                ("detach", id.to_owned())
            };
            aws([
                "iam",
                &format!("{verb}-{what}-policy"),
                &format!("--{what}-name"),
                name,
                "--policy-arn",
                &policy,
            ])
        }
        (Kind::IamPolicies | Kind::IamAttachedPolicies, Action::ShowDocument) => {
            match (item.state.as_deref(), scope) {
                (Some("inline"), Scope::IamUser(user)) => aws([
                    "iam",
                    "get-user-policy",
                    "--user-name",
                    user,
                    "--policy-name",
                    id,
                ]),
                (Some("inline"), Scope::IamRole(role)) => aws([
                    "iam",
                    "get-role-policy",
                    "--role-name",
                    role,
                    "--policy-name",
                    id,
                ]),
                (Some("inline"), _) => return None,
                _ => aws([
                    "iam",
                    "get-policy-version",
                    "--policy-arn",
                    id,
                    "--version-id",
                ])
                .arg(placeholder("default version"))
                .note(format!(
                    "cloudeck reads the default version first: {}",
                    line(&aws(["iam", "get-policy", "--policy-arn", id]).args)
                )),
            }
        }
        (Kind::IamAccessKeys, Action::ActivateKey | Action::DeactivateKey | Action::DeleteKey) => {
            let Scope::IamUser(user) = scope else {
                return None;
            };
            let key = |operation: &str| {
                aws(["iam", operation, "--user-name", user, "--access-key-id", id])
            };
            match spec.action {
                Action::DeleteKey => key("delete-access-key"),
                Action::ActivateKey => key("update-access-key").extend(["--status", "Active"]),
                _ => key("update-access-key").extend(["--status", "Inactive"]),
            }
        }
        (Kind::RdsInstances, Action::Start) => {
            aws(["rds", "start-db-instance", "--db-instance-identifier", id])
        }
        (Kind::RdsInstances, Action::Stop) => {
            aws(["rds", "stop-db-instance", "--db-instance-identifier", id])
        }
        (Kind::RdsInstances, Action::Reboot) => {
            aws(["rds", "reboot-db-instance", "--db-instance-identifier", id])
        }
        (Kind::RdsInstances, Action::Snapshot) => aws([
            "rds",
            "create-db-snapshot",
            "--db-instance-identifier",
            id,
            "--db-snapshot-identifier",
        ])
        // without a name, the one cloudeck would give it now
        .arg(if typed(0).is_empty() {
            rds::snapshot_name(id, now)
        } else {
            typed(0).to_owned()
        }),
        (Kind::EcsServices, Action::ForceDeployment | Action::SetDesiredCount) => {
            let Scope::Cluster(cluster) = scope else {
                return None;
            };
            let command = aws([
                "ecs",
                "update-service",
                "--cluster",
                cluster,
                "--service",
                id,
            ]);
            if spec.action == Action::ForceDeployment {
                command.arg("--force-new-deployment")
            } else {
                command.arg("--desired-count").arg(field(0))
            }
        }
        (Kind::EcsTasks, Action::StopTask) => {
            let Scope::Service { cluster, .. } = scope else {
                return None;
            };
            aws([
                "ecs",
                "stop-task",
                "--cluster",
                cluster,
                "--task",
                id,
                "--reason",
                "Stopped with cloudeck",
            ])
        }
        (
            Kind::Route53Zones | Kind::Route53Records,
            Action::CreateRecord | Action::ChangeRecord | Action::DeleteRecord,
        ) => {
            let zone = match (kind, scope) {
                (Kind::Route53Zones, _) => id,
                (_, Scope::Zone(zone)) => zone.as_str(),
                _ => return None,
            };
            let record = RecordId::parse(id);
            let batch = match spec.action {
                Action::CreateRecord => record_change(
                    "CREATE",
                    &field(0),
                    &field(1).to_uppercase(),
                    typed(2),
                    typed(3),
                ),
                Action::ChangeRecord => {
                    record_change("UPSERT", record.name, record.kind, typed(0), typed(1))
                }
                // a simple record is all in its row; the others have more than the list shows
                _ if item.state.as_deref() == Some("simple") && item.cells.len() > 3 => {
                    record_change(
                        "DELETE",
                        record.name,
                        record.kind,
                        &item.cells[2].text,
                        &item.cells[3].text,
                    )
                }
                _ => json!({
                    "Changes": [{
                        "Action": "DELETE",
                        "ResourceRecordSet": placeholder("the record as Route 53 has it"),
                    }],
                    "Comment": "cloudeck",
                }),
            };
            let command = aws([
                "route53",
                "change-resource-record-sets",
                "--hosted-zone-id",
                zone,
                "--change-batch",
            ])
            .arg(batch.to_string());
            match (spec.action, resource(kind, scope, item)) {
                (Action::DeleteRecord, Some(read)) => command.note(format!(
                    "a record is deleted exactly as it is; cloudeck reads it first: {}",
                    line(&read.args)
                )),
                _ => command,
            }
        }
        (Kind::BackupRecoveryPoints | Kind::BackupJobs, Action::BackupNow) => {
            let (vault, note) = match (kind, scope) {
                (Kind::BackupRecoveryPoints, Scope::Vault(vault)) => (
                    vault.clone(),
                    "the resource and the role are those of the recovery point: see its JSON",
                ),
                (Kind::BackupJobs, _) => (
                    placeholder("vault"),
                    "the vault, the resource and the role are those of the job: see its JSON",
                ),
                _ => return None,
            };
            aws([
                "backup",
                "start-backup-job",
                "--backup-vault-name",
                &vault,
                "--resource-arn",
                &placeholder("resource ARN"),
                "--iam-role-arn",
                &placeholder("role ARN"),
            ])
            .note(note)
        }
        (Kind::DynamoItems, Action::DeleteItem) => {
            let Scope::Table(table) = scope else {
                return None;
            };
            aws([
                "dynamodb",
                "delete-item",
                "--table-name",
                table,
                "--key",
                id,
            ])
        }
        (Kind::SqsQueues, Action::SendMessage) => {
            let command =
                aws(["sqs", "send-message", "--queue-url", id, "--message-body"]).arg(field(0));
            if fifo {
                let group = if typed(1).is_empty() {
                    "cloudeck"
                } else {
                    typed(1)
                };
                command
                    .extend(["--message-group-id", group, "--message-deduplication-id"])
                    .arg(placeholder("unique ID"))
            } else {
                command
            }
        }
        (Kind::SqsQueues, Action::PurgeQueue) => aws(["sqs", "purge-queue", "--queue-url", id]),
        (Kind::SnsTopics, Action::Publish) => {
            let command = aws(["sns", "publish", "--topic-arn", id])
                .option("--subject", typed(0))
                .arg("--message")
                .arg(field(1));
            if fifo {
                command
                    .extend([
                        "--message-group-id",
                        "cloudeck",
                        "--message-deduplication-id",
                    ])
                    .arg(placeholder("unique ID"))
            } else {
                command
            }
        }
        (Kind::SnsSubscriptions, Action::Unsubscribe) => {
            aws(["sns", "unsubscribe", "--subscription-arn", id])
        }
        (Kind::EksClusters, Action::UpdateKubeconfig) => update_kubeconfig(id),
        (Kind::EksNodeGroups, Action::SetDesiredCount) => {
            let Scope::EksCluster(cluster) = scope else {
                return None;
            };
            aws([
                "eks",
                "update-nodegroup-config",
                "--cluster-name",
                cluster,
                "--nodegroup-name",
                id,
                "--scaling-config",
            ])
            .arg(format!(
                "minSize={},maxSize={},desiredSize={}",
                placeholder("minimum"),
                placeholder("maximum"),
                field(0)
            ))
            .note("cloudeck reads the group's minimum and maximum first and keeps them")
        }
        (Kind::Secrets, Action::ShowValue | Action::CopyValue) => {
            aws(["secretsmanager", "get-secret-value", "--secret-id", id])
        }
        (Kind::Secrets, Action::PutValue) => secret(
            aws([
                "secretsmanager",
                "put-secret-value",
                "--secret-id",
                id,
                "--secret-string",
            ])
            .arg(field(0)),
        ),
        (Kind::Secrets, Action::RotateSecret) => {
            aws(["secretsmanager", "rotate-secret", "--secret-id", id])
        }
        (Kind::Distributions, Action::CreateInvalidation) => {
            let paths = cloudfront::paths(typed(0));
            let command = aws([
                "cloudfront",
                "create-invalidation",
                "--distribution-id",
                id,
                "--paths",
            ]);
            if paths.is_empty() {
                command.arg(field(0))
            } else {
                command.extend(paths)
            }
        }
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        catalog::KINDS,
        resource::{Cell, Effect},
    };

    fn now() -> Timestamp {
        "2026-11-30T12:00:00Z".parse().unwrap()
    }

    fn target() -> Target {
        Target {
            profile: "prod".into(),
            region: "eu-central-1".into(),
        }
    }

    /// A scope the list of `kind` can have. Every kind is named, so a new one has to be added here.
    fn scope_of(kind: Kind) -> Scope {
        let folder = |prefix: &str| Scope::Folder {
            bucket: "b".into(),
            region: "eu-west-1".into(),
            prefix: prefix.into(),
        };
        match kind {
            Kind::Ec2SecurityGroupRules => Scope::SecurityGroup("sg-1".into()),
            Kind::Ec2Containers => Scope::Instance("i-1".into()),
            Kind::Routes => Scope::RouteTable("rtb-1".into()),
            Kind::NetworkAclRules => Scope::NetworkAcl("acl-1".into()),
            Kind::S3Objects => folder("docs/"),
            Kind::S3Versions => Scope::Object {
                bucket: "b".into(),
                region: "eu-west-1".into(),
                key: "docs/a b.pdf".into(),
            },
            Kind::LambdaVersions => Scope::Function("resize".into()),
            Kind::LogStreams => Scope::LogGroup("/shop/api".into()),
            Kind::EcrImages => Scope::Repository("shop-api".into()),
            Kind::IamAttachedPolicies | Kind::IamAccessKeys => Scope::IamUser("alice".into()),
            Kind::RdsSnapshots => Scope::Database("shop-db".into()),
            Kind::EcsServices => Scope::Cluster("shop".into()),
            Kind::EcsTasks => Scope::Service {
                cluster: "shop".into(),
                service: "api".into(),
            },
            Kind::Route53Records => Scope::Zone("Z1".into()),
            Kind::BackupRecoveryPoints => Scope::Vault("vault".into()),
            Kind::DynamoItems => Scope::Table("orders".into()),
            Kind::SnsSubscriptions => {
                Scope::Topic("arn:aws:sns:eu-central-1:111122223333:a".into())
            }
            Kind::EksNodeGroups => Scope::EksCluster("k8s".into()),
            Kind::TargetGroups => Scope::LoadBalancer("arn:lb".into()),
            Kind::Targets => Scope::TargetGroup("arn:tg".into()),
            Kind::Invalidations => Scope::Distribution("E1".into()),
            Kind::CostTagValues => Scope::CostTag("Project".into()),
            Kind::TagValues => Scope::TagKey("Project".into()),
            Kind::TaggedResources => Scope::Tag {
                key: "Project".into(),
                value: Some("shop".into()),
            },
            Kind::Ec2Instances
            | Kind::Ec2Volumes
            | Kind::Ec2Addresses
            | Kind::Ec2SecurityGroups
            | Kind::Ec2Snapshots
            | Kind::Ec2Images
            | Kind::Ec2KeyPairs
            | Kind::Ec2LaunchTemplates
            | Kind::Vpcs
            | Kind::Subnets
            | Kind::RouteTables
            | Kind::InternetGateways
            | Kind::NatGateways
            | Kind::VpcEndpoints
            | Kind::NetworkAcls
            | Kind::NetworkInterfaces
            | Kind::PeeringConnections
            | Kind::S3Buckets
            | Kind::LambdaFunctions
            | Kind::LogGroups
            | Kind::EcrRepositories
            | Kind::SsmParameters
            | Kind::SsmDocuments
            | Kind::SsmCommands
            | Kind::IamUsers
            | Kind::IamRoles
            | Kind::IamPolicies
            | Kind::RdsInstances
            | Kind::EcsClusters
            | Kind::Route53Zones
            | Kind::BackupVaults
            | Kind::BackupJobs
            | Kind::DynamoTables
            | Kind::SqsQueues
            | Kind::SnsTopics
            | Kind::EksClusters
            | Kind::LoadBalancers
            | Kind::Secrets
            | Kind::Distributions
            | Kind::CostMonths
            | Kind::CostServices
            | Kind::CostTags
            | Kind::TagKeys => Scope::Region,
        }
    }

    /// Items in every state an action depends on, also a task that knows its logs and its shell, and a folder.
    fn items(kind: Kind) -> Vec<Item> {
        let mut items: Vec<Item> = [
            "",
            "running",
            "stopped",
            "available",
            "associated",
            "latest",
            "delete marker",
            "SecureString",
            "inline",
            "Active",
            "Inactive",
            "simple",
            "RUNNING",
            "FIFO",
            "rotating",
            "egress",
        ]
        .into_iter()
        // only the policies of a user or role can be inline
        .filter(|state| *state != "inline" || kind == Kind::IamAttachedPolicies)
        .map(|state| Item::new("x", "x", vec![]).state(state))
        .collect();
        if kind == Kind::S3Objects {
            items.push(Item::new("docs/", "docs/", vec![]));
        }
        items.push(
            Item::new("task", "task", vec![])
                .state("RUNNING")
                .logs(LogSource::CloudWatch {
                    group: "/ecs/api".into(),
                    stream: Some("ecs/api/1".into()),
                })
                .shell(Shell::Task {
                    cluster: "shop".into(),
                    task: "task".into(),
                    container: "api".into(),
                }),
        );
        items
    }

    fn defaults(spec: &ActionSpec) -> Vec<String> {
        spec.fields
            .iter()
            .map(|field| field.default.clone())
            .collect()
    }

    fn spec(kind: Kind, scope: &Scope, item: &Item, action: Action) -> ActionSpec {
        catalog::actions(kind, scope, item)
            .into_iter()
            .find(|spec| spec.action == action)
            .unwrap_or_else(|| panic!("{kind:?} has no {action:?}"))
    }

    /// The line of an action on `item` with these inputs.
    fn run(kind: Kind, item: &Item, action: Action, inputs: &[&str]) -> String {
        let scope = scope_of(kind);
        let inputs: Vec<String> = inputs.iter().map(|input| (*input).to_owned()).collect();
        super::action(
            kind,
            &scope,
            item,
            &spec(kind, &scope, item, action),
            &inputs,
            now(),
        )
        .unwrap()
        .line(&target())
    }

    /// What somebody might type into the form of `spec`: its defaults, and something where a field starts empty.
    fn typed(spec: &ActionSpec) -> Vec<String> {
        spec.fields
            .iter()
            .map(|field| match field.label {
                _ if !field.default.is_empty() => field.default.clone(),
                // has to be there: the AWS CLI opens it
                "File" => std::env::var("CLOUDECK_CHECK_FILE").unwrap_or_default(),
                "Instance IDs" => "i-0a1b2c3d4e5f60001, i-0a1b2c3d4e5f60002".into(),
                "Parameters" => "Release=1; Mode=fast".into(),
                "Policy ARN" => "arn:aws:iam::aws:policy/ReadOnlyAccess".into(),
                "Values" => "203.0.113.7".into(),
                "Body" | "Message" => "it's a test".into(),
                _ => String::new(),
            })
            .collect()
    }

    /// Every command for what the demo shows, as a JSON array of arguments per line. `scripts/check-cli.py` gives
    /// them to the AWS CLI, without credentials and with an endpoint nobody listens on, to see that it takes them.
    #[tokio::test]
    #[ignore = "prints the commands for scripts/check-cli.py"]
    async fn prints_every_command_of_the_demo() {
        use crate::backend::{Backend, DemoBackend};
        let demo = DemoBackend::fixed(now());
        let target = Target {
            profile: DemoBackend::FIRST_PROFILE.into(),
            region: "eu-central-1".into(),
        };
        let mut lists: Vec<(Kind, Scope)> = catalog::top_level()
            .map(|info| (info.kind, Scope::Region))
            .collect();
        let mut seen = std::collections::HashSet::new();
        let mut shapes = std::collections::HashSet::new();
        // one of every shape is enough: the operation and its options
        let mut print = |command: Option<Command>| {
            let Some(command) = command else { return };
            let shape: Vec<String> = command
                .args
                .iter()
                .enumerate()
                .filter(|(index, arg)| *index < 2 || arg.starts_with("--"))
                .map(|(_, arg)| arg.clone())
                .collect();
            if shapes.insert(shape) {
                println!("{}", serde_json::to_string(&command.args).unwrap());
            }
        };
        while let Some((kind, scope)) = lists.pop() {
            if !seen.insert((kind, scope.clone())) {
                continue;
            }
            print(list(kind, &scope, now()));
            let Ok(page) = demo.list(&target, kind, &scope, None).await else {
                continue;
            };
            for item in &page.items {
                print(resource(kind, &scope, item));
                lists.extend(item.open.clone());
                for spec in catalog::actions(kind, &scope, item) {
                    print(action(kind, &scope, item, &spec, &typed(&spec), now()));
                    lists.extend(
                        catalog::list_of(spec.action, kind, &scope, item)
                            .map(|(kind, scope, _)| (kind, scope)),
                    );
                }
            }
        }
        assert!(seen.len() > KINDS.len() / 2, "{} lists", seen.len());
    }

    #[test]
    fn arguments_are_quoted_where_a_shell_needs_it() {
        assert_eq!(quote("i-0abc"), "i-0abc");
        assert_eq!(
            quote("Name=group-id,Values=sg-1"),
            "Name=group-id,Values=sg-1"
        );
        assert_eq!(quote("/*"), "'/*'");
        assert_eq!(quote("two words"), "'two words'");
        assert_eq!(quote("it's"), r"'it'\''s'");
        assert_eq!(quote(""), "''");
        assert_eq!(quote("$HOME"), "'$HOME'");
        assert_eq!(quote("<association ID>"), "'<association ID>'");
    }

    #[test]
    fn a_line_ends_with_the_profile_and_the_region() {
        let command = aws(["ec2", "describe-instances", "--instance-ids", "i-1"]);
        assert_eq!(
            command.line(&target()),
            "aws ec2 describe-instances --instance-ids i-1 --profile prod --region eu-central-1"
        );
    }

    #[test]
    fn every_list_has_a_command() {
        for info in KINDS {
            let scope = scope_of(info.kind);
            let command = list(info.kind, &scope, now());
            assert!(command.is_some(), "{:?}", info.kind);
            if info.top_level {
                assert_eq!(scope, Scope::Region, "{:?}", info.kind);
            }
        }
    }

    #[test]
    fn every_action_has_a_command_unless_nothing_leaves_the_computer() {
        let mut seen = std::collections::HashSet::new();
        for info in KINDS {
            let scope = scope_of(info.kind);
            for item in items(info.kind) {
                for spec in catalog::actions(info.kind, &scope, &item) {
                    let command = action(info.kind, &scope, &item, &spec, &defaults(&spec), now());
                    assert_eq!(
                        command.is_none(),
                        spec.effect == Effect::Local,
                        "{:?} {:?} of {:?}",
                        info.kind,
                        spec.action,
                        item.state
                    );
                    seen.insert(spec.action);
                }
            }
        }
        // the states above reach the actions that depend on one
        for action in [
            Action::Start,
            Action::Stop,
            Action::Disassociate,
            Action::Release,
            Action::RestoreVersion,
            Action::DetachPolicy,
            Action::ActivateKey,
            Action::DeactivateKey,
            Action::ChangeRecord,
            Action::StopTask,
            Action::RotateSecret,
            Action::Shell,
            Action::Events,
        ] {
            assert!(seen.contains(&action), "{action:?}");
        }
    }

    #[test]
    fn raw_json_of_objects_but_not_of_folders() {
        let scope = scope_of(Kind::S3Objects);
        let file = Item::new("docs/a.pdf", "a.pdf", vec![]);
        assert_eq!(
            resource(Kind::S3Objects, &scope, &file).unwrap().args,
            [
                "s3api",
                "head-object",
                "--bucket",
                "b",
                "--key",
                "docs/a.pdf"
            ]
        );
        assert_eq!(
            resource(Kind::S3Objects, &scope, &Item::new("docs/x/", "x/", vec![])),
            None
        );
    }

    #[test]
    fn lists_below_a_resource_name_it() {
        let line = |kind| list(kind, &scope_of(kind), now()).unwrap().line(&target());
        assert_eq!(
            line(Kind::S3Objects),
            "aws s3api list-objects-v2 --bucket b --prefix docs/ --delimiter / --profile prod --region eu-central-1"
        );
        assert!(line(Kind::Ec2SecurityGroupRules).contains("--filters Name=group-id,Values=sg-1"));
        assert!(line(Kind::TaggedResources).contains("--tag-filters Key=Project,Values=shop"));
        let groups = Scope::SecurityGroups(vec!["sg-1".into(), "sg-2".into()]);
        assert_eq!(
            list(Kind::Ec2SecurityGroups, &groups, now()).unwrap().args,
            [
                "ec2",
                "describe-security-groups",
                "--group-ids",
                "sg-1",
                "sg-2"
            ]
        );
        let spaced = Scope::Tag {
            key: "Cost Center".into(),
            value: None,
        };
        assert!(
            list(Kind::TaggedResources, &spaced, now())
                .unwrap()
                .line(&target())
                .contains(r#"--tag-filters '[{"Key":"Cost Center"}]'"#)
        );
    }

    #[test]
    fn what_is_in_a_vpc_is_found_with_its_filter() {
        let vpc = Scope::Vpc("vpc-1".into());
        let line = |kind| list(kind, &vpc, now()).unwrap().line(&target());
        assert_eq!(
            line(Kind::RouteTables),
            "aws ec2 describe-route-tables --filters Name=vpc-id,Values=vpc-1 --profile prod --region eu-central-1"
        );
        assert!(
            line(Kind::InternetGateways).contains("--filters Name=attachment.vpc-id,Values=vpc-1")
        );
        assert!(
            line(Kind::NatGateways)
                .contains("describe-nat-gateways --filter Name=vpc-id,Values=vpc-1"),
            "this one calls it --filter"
        );
        assert!(
            line(Kind::Ec2Instances)
                .contains("describe-instances --filters Name=vpc-id,Values=vpc-1")
        );
        let subnets = list(Kind::Subnets, &vpc, now()).unwrap();
        assert_eq!(
            subnets.args,
            [
                "ec2",
                "describe-subnets",
                "--filters",
                "Name=vpc-id,Values=vpc-1"
            ]
        );
        assert!(
            subnets
                .note
                .unwrap()
                .ends_with("aws ec2 describe-route-tables --filters Name=vpc-id,Values=vpc-1")
        );
        let peering = list(Kind::PeeringConnections, &vpc, now()).unwrap();
        assert_eq!(
            peering.args[3],
            "Name=requester-vpc-info.vpc-id,Values=vpc-1"
        );
        assert!(
            peering
                .note
                .unwrap()
                .contains("Name=accepter-vpc-info.vpc-id,Values=vpc-1")
        );
        // every list the actions of a VPC open is limited to it
        let item = Item::new("vpc-1", "shop", vec![]);
        let mut opened = 0;
        for spec in catalog::actions(Kind::Vpcs, &Scope::Region, &item) {
            if let Action::Open(kind) = spec.action {
                let command = action(Kind::Vpcs, &Scope::Region, &item, &spec, &[], now()).unwrap();
                assert!(
                    command
                        .args
                        .iter()
                        .any(|arg| arg.ends_with("vpc-id,Values=vpc-1")),
                    "{kind:?}"
                );
                opened += 1;
            }
        }
        assert!(opened > 5);
        assert_eq!(
            list(
                Kind::NetworkInterfaces,
                &Scope::Subnet("subnet-1".into()),
                now()
            )
            .unwrap()
            .args[3],
            "Name=subnet-id,Values=subnet-1"
        );
        assert_eq!(
            list(Kind::Subnets, &Scope::Region, now()).unwrap().args,
            ["ec2", "describe-subnets"]
        );
    }

    #[test]
    fn details_made_of_more_than_one_request_name_the_others() {
        let note = |kind, id: &str| {
            resource(kind, &Scope::Region, &Item::new(id, "shop", vec![]))
                .unwrap()
                .note
                .unwrap()
        };
        assert_eq!(
            note(Kind::Vpcs, "vpc-1"),
            "its DNS settings: aws ec2 describe-vpc-attribute --vpc-id vpc-1 --attribute enableDnsSupport, \
             and the same with enableDnsHostnames"
        );
        assert!(note(Kind::Subnets, "subnet-1").ends_with(
            "aws ec2 describe-route-tables --filters Name=association.subnet-id,Values=subnet-1"
        ));
        assert!(
            note(Kind::Ec2LaunchTemplates, "lt-1").ends_with(
                "aws ec2 describe-launch-template-versions --launch-template-id lt-1 --versions '$Default'"
            ),
            "quoted, or the shell takes it for a variable"
        );
    }

    #[test]
    fn routes_and_acl_rules_are_picked_out_of_their_table() {
        let table = scope_of(Kind::Routes);
        let route = |destination: &str| {
            resource(
                Kind::Routes,
                &table,
                &Item::new(destination, destination, vec![]),
            )
            .unwrap()
        };
        assert_eq!(
            route("0.0.0.0/0").line(&target()),
            "aws ec2 describe-route-tables --route-table-ids rtb-1 \
             --query 'RouteTables[0].Routes[?DestinationCidrBlock==`\"0.0.0.0/0\"`] | [0]' \
             --profile prod --region eu-central-1"
        );
        assert!(route("::/0").args[5].contains("DestinationIpv6CidrBlock==`\"::/0\"`"));
        assert!(route("pl-6ea54007").args[5].contains("DestinationPrefixListId"));
        assert_eq!(
            list(Kind::Routes, &table, now()).unwrap().args[5],
            "RouteTables[0].Routes"
        );
        let acl = scope_of(Kind::NetworkAclRules);
        let rule = |id: &str| resource(Kind::NetworkAclRules, &acl, &Item::new(id, id, vec![]));
        assert_eq!(
            rule("out 100").unwrap().args[5],
            "NetworkAcls[0].Entries[?RuleNumber==`100` && Egress==`true`] | [0]"
        );
        assert!(rule("in 32767").unwrap().args[5].contains("Egress==`false`"));
        assert_eq!(rule("nonsense"), None);
    }

    #[test]
    fn containers_are_read_by_a_script_through_run_command() {
        let command = list(Kind::Ec2Containers, &scope_of(Kind::Ec2Containers), now()).unwrap();
        let line = command.line(&target());
        assert!(line.starts_with(
            "aws ssm send-command --document-name AWS-RunShellScript --instance-ids i-1 --parameters '{\"commands\":[\"if ! command -v docker"
        ));
        assert!(
            line.contains(r#"exit 0; fi\necho \"--- ps\"\ndocker ps -a --no-trunc --format json"#)
        );
        assert!(line.contains(
            r#""executionTimeout":["50"]}' --comment 'cloudeck: containers' --timeout-seconds 60"#
        ));
        assert!(!line.contains('\n'), "the script's lines are escaped");
        assert!(
            command
                .note
                .unwrap()
                .contains("aws ssm get-command-invocation --command-id '<command ID>'")
        );
    }

    #[test]
    fn cost_lists_show_their_months_and_what_a_request_costs() {
        let months = list(Kind::CostMonths, &Scope::Region, now()).unwrap();
        assert_eq!(
            months.args,
            [
                "ce",
                "get-cost-and-usage",
                "--time-period",
                "Start=2025-12-01,End=2026-12-01",
                "--granularity",
                "MONTHLY",
                "--metrics",
                "UnblendedCost"
            ]
        );
        assert!(months.note.unwrap().contains("1 cent"));
        let tag = Scope::Tag {
            key: "Project".into(),
            value: Some("shop".into()),
        };
        let line = list(Kind::CostServices, &tag, now())
            .unwrap()
            .line(&target());
        assert!(line.contains("--time-period Start=2026-10-01,End=2026-12-01"));
        assert!(line.contains("--group-by Type=DIMENSION,Key=SERVICE"));
        assert!(line.contains(r#"--filter '{"Tags":{"Key":"Project","Values":["shop"]}}'"#));
        let values = list(Kind::CostTagValues, &scope_of(Kind::CostTagValues), now()).unwrap();
        assert!(values.args.contains(&"Type=TAG,Key=Project".to_owned()));
        // still no raw JSON: `J` would cost a cent
        assert_eq!(
            resource(
                Kind::CostMonths,
                &Scope::Region,
                &Item::new("2026-11", "Nov", vec![])
            ),
            None
        );
    }

    #[test]
    fn what_is_typed_goes_into_the_command() {
        let instance = Item::new("i-1", "web", vec![]).state("running");
        assert_eq!(
            run(Kind::Ec2Instances, &instance, Action::Stop, &[]),
            "aws ec2 stop-instances --instance-ids i-1 --profile prod --region eu-central-1"
        );
        let group = Item::new("sg-1", "web", vec![]);
        assert_eq!(
            run(
                Kind::Ec2SecurityGroups,
                &group,
                Action::AddRule,
                &["in", "tcp", "8000-8100", "203.0.113.0/24", "the office"]
            ),
            "aws ec2 authorize-security-group-ingress --group-id sg-1 --ip-permissions \
             '[{\"FromPort\":8000,\"IpProtocol\":\"tcp\",\"IpRanges\":[{\"CidrIp\":\"203.0.113.0/24\",\
             \"Description\":\"the office\"}],\"ToPort\":8100}]' --profile prod --region eu-central-1"
        );
        let rule = Item::new("sgr-1", "out all", vec![]).state("egress");
        assert!(
            run(Kind::Ec2SecurityGroupRules, &rule, Action::RemoveRule, &[]).contains(
                "revoke-security-group-egress --group-id sg-1 --security-group-rule-ids sgr-1"
            )
        );
        let distribution = Item::new("E1", "shop.example.com", vec![]);
        assert!(
            run(
                Kind::Distributions,
                &distribution,
                Action::CreateInvalidation,
                &["/* index.html"]
            )
            .contains("--distribution-id E1 --paths '/*' /index.html")
        );
        let document = Item::new("Deploy", "Deploy", vec![]);
        assert!(
            run(
                Kind::SsmDocuments,
                &document,
                Action::RunDocument,
                &["i-1, i-2", "Release=1; Mode=fast", "cloudeck"]
            )
            .contains(
                r#"--instance-ids i-1 i-2 --parameters '{"Mode":["fast"],"Release":["1"]}' --comment cloudeck"#
            )
        );
        let group = Item::new("/shop/api", "/shop/api", vec![]);
        assert!(
            run(Kind::LogGroups, &group, Action::SetRetention, &["never"])
                .contains("logs delete-retention-policy --log-group-name /shop/api")
        );
        assert!(
            run(Kind::LogGroups, &group, Action::SetRetention, &["14"]).contains(
                "logs put-retention-policy --log-group-name /shop/api --retention-in-days 14"
            )
        );
        assert!(
            run(Kind::LogGroups, &group, Action::Events, &[])
                .contains("aws logs tail /shop/api --since 30m")
        );
        let database = Item::new("shop-db", "shop-db", vec![]).state("available");
        assert!(
            run(Kind::RdsInstances, &database, Action::Snapshot, &[""])
                .contains("--db-snapshot-identifier shop-db-cloudeck-20261130-1200")
        );
    }

    #[test]
    fn records_change_as_a_batch() {
        let zone = Item::new("Z1", "example.com", vec![]);
        assert!(
            run(
                Kind::Route53Zones,
                &zone,
                Action::CreateRecord,
                &["www.example.com", "a", "300", "203.0.113.7, 203.0.113.8"]
            )
            .contains(
                "route53 change-resource-record-sets --hosted-zone-id Z1 --change-batch \
                 '{\"Changes\":[{\"Action\":\"CREATE\",\"ResourceRecordSet\":{\"Name\":\"www.example.com\",\
                 \"ResourceRecords\":[{\"Value\":\"203.0.113.7\"},{\"Value\":\"203.0.113.8\"}],\"TTL\":300,\
                 \"Type\":\"A\"}}],\"Comment\":\"cloudeck\"}'"
            )
        );
        // a simple record is deleted as its row shows it, another one as Route 53 has it
        let scope = scope_of(Kind::Route53Records);
        let delete = |record: &Item| {
            action(
                Kind::Route53Records,
                &scope,
                record,
                &spec(Kind::Route53Records, &scope, record, Action::DeleteRecord),
                &[],
                now(),
            )
            .unwrap()
        };
        let cells = |value: &str| {
            vec![
                Cell::text("www.example.com"),
                Cell::text("A"),
                Cell::number("300", 300),
                Cell::text(value),
                Cell::empty(),
            ]
        };
        let simple = Item::new(
            "www.example.com. A",
            "www.example.com",
            cells("203.0.113.7, 203.0.113.8"),
        )
        .state("simple");
        assert_eq!(
            delete(&simple).args[5],
            "{\"Changes\":[{\"Action\":\"DELETE\",\"ResourceRecordSet\":{\"Name\":\"www.example.com.\",\
             \"ResourceRecords\":[{\"Value\":\"203.0.113.7\"},{\"Value\":\"203.0.113.8\"}],\"TTL\":300,\
             \"Type\":\"A\"}}],\"Comment\":\"cloudeck\"}"
        );
        let alias = Item::new(
            "www.example.com. A",
            "www.example.com",
            cells("alias → d111111abcdef8.cloudfront.net"),
        )
        .state("alias");
        let delete = delete(&alias);
        assert!(
            delete.args[5].contains(r#""ResourceRecordSet":"<the record as Route 53 has it>""#)
        );
        assert!(
            delete
                .note
                .unwrap()
                .contains("--start-record-name www.example.com. --start-record-type A")
        );
    }

    #[test]
    fn what_is_missing_or_looked_up_shows_as_a_placeholder() {
        let user = Item::new("alice", "alice", vec![]);
        assert!(
            run(Kind::IamUsers, &user, Action::AttachPolicy, &[""])
                .contains("iam attach-user-policy --user-name alice --policy-arn '<Policy ARN>'")
        );
        let address = Item::new("eipalloc-1", "web", vec![]).state("associated");
        let scope = Scope::Region;
        let disassociate = action(
            Kind::Ec2Addresses,
            &scope,
            &address,
            &spec(Kind::Ec2Addresses, &scope, &address, Action::Disassociate),
            &[],
            now(),
        )
        .unwrap();
        assert_eq!(
            disassociate.args,
            [
                "ec2",
                "disassociate-address",
                "--association-id",
                "<association ID>"
            ]
        );
        assert!(
            disassociate
                .note
                .unwrap()
                .ends_with("aws ec2 describe-addresses --allocation-ids eipalloc-1")
        );
        let queue = Item::new("https://sqs/q.fifo", "q.fifo", vec![]).state("FIFO");
        assert!(
            run(Kind::SqsQueues, &queue, Action::SendMessage, &["hello", ""]).contains(
                "--message-body hello --message-group-id cloudeck --message-deduplication-id '<unique ID>'"
            )
        );
    }

    #[test]
    fn secret_values_never_show() {
        for (kind, state) in [(Kind::SsmParameters, "SecureString"), (Kind::Secrets, "")] {
            let item = Item::new("db-password", "db-password", vec![]).state(state);
            let line = run(kind, &item, Action::PutValue, &["hunter2"]);
            assert!(!line.contains("hunter2"), "{line}");
            assert!(
                line.contains("'file://<file with the new value>'"),
                "{line}"
            );
        }
        // a plain parameter is no secret
        let plain = Item::new("smtp-host", "smtp-host", vec![]).state("String");
        assert!(
            run(
                Kind::SsmParameters,
                &plain,
                Action::PutValue,
                &["smtp.example.com"]
            )
            .contains("--value smtp.example.com --overwrite")
        );
    }

    #[test]
    fn objects_are_named_by_bucket_key_and_version() {
        let file = Item::new("docs/a.pdf", "a.pdf", vec![]);
        assert!(
            run(Kind::S3Objects, &file, Action::Download, &["/tmp/a.pdf"]).contains(
                "aws s3api get-object --bucket b --key docs/a.pdf /tmp/a.pdf --profile prod"
            )
        );
        assert!(
            run(Kind::S3Objects, &file, Action::PresignedUrl, &["2"])
                .contains("aws s3 presign s3://b/docs/a.pdf --expires-in 7200")
        );
        assert!(
            run(
                Kind::S3Objects,
                &file,
                Action::Upload,
                &["/tmp/new.pdf", "docs/"]
            )
            .contains("s3api put-object --bucket b --key docs/new.pdf --body /tmp/new.pdf")
        );
        let version = Item::new("v1", "a b.pdf", vec![]);
        assert!(
            run(Kind::S3Versions, &version, Action::RestoreVersion, &[]).contains(
                "s3api copy-object --bucket b --key 'docs/a b.pdf' --copy-source 'b/docs/a%20b.pdf?versionId=v1'"
            )
        );
        assert!(
            run(Kind::S3Versions, &version, Action::DeleteObject, &[])
                .contains("delete-object --bucket b --key 'docs/a b.pdf' --version-id v1")
        );
    }

    #[test]
    fn shells_through_session_manager_and_ecs_exec() {
        let on_instance = shell(&Shell::Instance {
            id: "i-1".into(),
            command: Some("sudo docker exec -it web sh".into()),
        });
        assert_eq!(
            on_instance.args,
            [
                "ssm",
                "start-session",
                "--target",
                "i-1",
                "--document-name",
                "AWS-StartInteractiveCommand",
                "--parameters",
                r#"{"command":["sudo docker exec -it web sh"]}"#
            ]
        );
        let in_task = shell(&Shell::Task {
            cluster: "c".into(),
            task: "t".into(),
            container: "api".into(),
        });
        assert_eq!(
            with_target(&in_task.args, &target()),
            [
                "ecs",
                "execute-command",
                "--cluster",
                "c",
                "--task",
                "t",
                "--container",
                "api",
                "--interactive",
                "--command",
                "/bin/sh",
                "--profile",
                "prod",
                "--region",
                "eu-central-1"
            ]
        );
        assert_eq!(
            update_kubeconfig("k8s").line(&target()),
            "aws eks update-kubeconfig --name k8s --profile prod --region eu-central-1"
        );
    }

    #[test]
    fn logs_as_far_back_as_the_view_reads() {
        let group = LogSource::CloudWatch {
            group: "/shop/api".into(),
            stream: None,
        };
        assert_eq!(
            logs(&group, 30, None).unwrap().args,
            ["logs", "tail", "/shop/api", "--since", "30m"]
        );
        let stream = LogSource::CloudWatch {
            group: "/shop/api".into(),
            stream: Some("2026/11/30/[$LATEST]abc".into()),
        };
        assert_eq!(
            logs(&stream, 60 * 24 * 7, Some("ERROR"))
                .unwrap()
                .line(&target()),
            "aws logs tail /shop/api --since 1w --log-stream-names '2026/11/30/[$LATEST]abc' --filter-pattern ERROR \
             --profile prod --region eu-central-1"
        );
        assert_eq!(since(180), "3h");
        assert_eq!(since(60 * 24 * 30), "30d");
        assert_eq!(since(45), "45m");
        let tail = live_tail("/shop/api");
        assert_eq!(
            tail.args,
            [
                "logs",
                "start-live-tail",
                "--log-group-identifiers",
                "<ARN of the log group>"
            ]
        );
        assert!(
            tail.note
                .unwrap()
                .ends_with("aws logs describe-log-groups --log-group-name-prefix /shop/api")
        );
    }

    #[test]
    fn shells_and_logs_of_containers() {
        let container = Item::new("shop-api-1", "shop-api-1", vec![]);
        assert!(
            run(Kind::Ec2Containers, &container, Action::ContainerShell, &[]).contains(
                r#"aws ssm start-session --target i-1 --document-name AWS-StartInteractiveCommand --parameters '{"command":["sudo docker exec -it shop-api-1 sh"]}'"#
            )
        );
        assert!(
            run(Kind::Ec2Containers, &container, Action::ContainerLogs, &[])
                .contains("docker logs --timestamps --tail 300 shop-api-1")
        );
        let scope = scope_of(Kind::Ec2Containers);
        let unsafe_name = Item::new("a; rm -rf /", "a", vec![]);
        for action in [Action::ContainerShell, Action::ContainerLogs] {
            assert_eq!(
                super::action(
                    Kind::Ec2Containers,
                    &scope,
                    &unsafe_name,
                    &spec(Kind::Ec2Containers, &scope, &unsafe_name, action),
                    &[],
                    now()
                ),
                None
            );
        }
    }
}
