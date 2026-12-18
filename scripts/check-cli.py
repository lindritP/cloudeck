"""Gives the AWS CLI commands cloudeck shows to the AWS CLI, to see that it takes them.

Nothing reaches AWS: the commands run without a profile and with made-up credentials, against an endpoint nobody
listens on, and with a proxy nobody listens on for whatever would go elsewhere. A command passes when the AWS CLI
gets as far as connecting, which is after it has checked the arguments.

    python3 scripts/check-cli.py
"""
import json, os, re, subprocess, sys, tempfile
from concurrent.futures import ThreadPoolExecutor

NOBODY = "http://127.0.0.1:9"
TEST = "cli::tests::prints_every_command_of_the_demo"
# These answer without asking AWS.
OFFLINE = [["s3", "presign"]]


def placeholders(file):
    """What the commands leave open, and something the AWS CLI can check in its place."""
    return {
        "<minimum>": "1",
        "<maximum>": "5",
        "<unique ID>": "1",
        "<association ID>": "eipassoc-0d3m0000000000001",
        "<default version>": "v1",
        "<resource ARN>": "arn:aws:ec2:eu-central-1:111122223333:volume/vol-0d3m0000000000000",
        "<role ARN>": "arn:aws:iam::111122223333:role/service-role/AWSBackupDefaultServiceRole",
        "<ARN of the log group>": "arn:aws:logs:eu-central-1:111122223333:log-group:/shop/api",
        "<file with the new value>": file,
    }


def commands(file):
    """The commands of the demo as lists of arguments, from the test that prints them."""
    # the whole workspace: one crate alone resolves other features and builds the AWS SDK a second time
    test = subprocess.run(
        ["cargo", "test", "-q", "--workspace", "--", "--ignored", "--nocapture", "--exact", TEST],
        env={**os.environ, "CLOUDECK_CHECK_FILE": file},
        capture_output=True,
        text=True,
    )
    if test.returncode != 0:
        sys.exit(test.stdout + test.stderr)
    return [json.loads(line) for line in test.stdout.splitlines() if line.startswith("[")]


def filled(args, values):
    def fill(match):
        if match.group(0) not in values:
            raise KeyError(match.group(0))
        return values[match.group(0)]

    return [re.sub(r"<[^<>]+>", fill, arg) for arg in args]


def check(args, values, home):
    """None if the AWS CLI takes the command, or what it says against it."""
    try:
        args = filled(args, values)
    except KeyError as unknown:
        return f"no value for {unknown.args[0]} in this script"
    env = {
        "PATH": os.environ["PATH"],
        "HOME": home,
        "AWS_CONFIG_FILE": os.path.join(home, "config"),
        "AWS_SHARED_CREDENTIALS_FILE": os.path.join(home, "credentials"),
        "AWS_ACCESS_KEY_ID": "check",
        "AWS_SECRET_ACCESS_KEY": "check",
        "AWS_EC2_METADATA_DISABLED": "true",
        "AWS_MAX_ATTEMPTS": "1",
        "AWS_PAGER": "",
        "HTTPS_PROXY": NOBODY,
    }
    try:
        aws = subprocess.run(
            ["aws", *args, "--region", "eu-central-1", "--endpoint-url", NOBODY],
            env=env,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=120,
        )
    except subprocess.TimeoutExpired:
        return "no answer"
    if "Could not connect to the endpoint URL" in aws.stderr:
        return None
    if aws.returncode == 0 and args[:2] in OFFLINE:
        return None
    return aws.stderr.strip() or f"exit code {aws.returncode}: {aws.stdout.strip()}"


def main():
    with tempfile.TemporaryDirectory() as home:
        file = os.path.join(home, "value")
        with open(file, "w") as out:
            out.write("made up")
        values = placeholders(file)
        all_commands = commands(file)
        with ThreadPoolExecutor(8) as pool:
            answers = list(pool.map(lambda args: check(args, values, home), all_commands))
    failed = 0
    for args, answer in zip(all_commands, answers):
        if answer is not None:
            failed += 1
            print("aws " + " ".join(args))
            print("    " + answer.replace("\n", "\n    ") + "\n")
    print(f"{len(all_commands) - failed} of {len(all_commands)} commands pass")
    sys.exit(1 if failed or not all_commands else 0)


if __name__ == "__main__":
    main()
