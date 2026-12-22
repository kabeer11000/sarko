#!/usr/bin/env bash
# Launch (or relaunch after a spot reclaim) the Linux build VM, then point ~/.ssh/config at it.
#   bash scripts/linux-vm/launch.sh            # prints the new address; then run setup.sh
# Costs money while it runs (spot, about $0.18/h for m6id.2xlarge): only with the owner's OK.
# Terminate with: aws ec2 terminate-instances --region us-east-1 --instance-ids <id>
# x86_64 only (the Windows cross builds and the x86_64 Linux port need it). Tries the zones
# and types in order; spot capacity in a zone comes and goes.
set -euo pipefail
export MSYS_NO_PATHCONV=1   # Git Bash would rewrite /dev/sda1 into a Windows path
REGION=us-east-1
AMI="${SARKO_VM_AMI:-ami-0a084a1652a5603a3}"      # Ubuntu 24.04 x86_64 (the owner's first VM)
SG="${SARKO_VM_SG:-sg-046e8c1259cf9573a}"         # SSH from the owner's IP only
TYPES="${SARKO_VM_TYPES:-m6id.2xlarge m5d.2xlarge m6id.4xlarge}"
ZONES="${SARKO_VM_ZONES:-us-east-1c us-east-1a us-east-1d us-east-1b us-east-1f}"
PUB=$(cat "$HOME/.ssh/id_ed25519.pub")
# SARKO_VM_ONDEMAND=1: on-demand (~$0.47/h) instead of spot, which can be reclaimed mid-build.
market="--instance-market-options MarketType=spot,SpotOptions={SpotInstanceType=one-time,InstanceInterruptionBehavior=terminate}"
[ -n "${SARKO_VM_ONDEMAND:-}" ] && market=
# cloud-init: this machine's key for ubuntu; the local NVMe (instance store) at /mnt/nvme.
userdata=$(cat <<EOF
#!/bin/bash
echo "$PUB" >> /home/ubuntu/.ssh/authorized_keys
dev=\$(lsblk -dpno NAME,MODEL | awk '/Instance Storage/ {print \$1; exit}')
if [ -n "\$dev" ]; then mkfs.ext4 -q -F "\$dev"; mkdir -p /mnt/nvme; mount -o noatime "\$dev" /mnt/nvme; chown ubuntu:ubuntu /mnt/nvme; fi
EOF
)
for type in $TYPES; do
  for az in $ZONES; do
    subnet=$(aws ec2 describe-subnets --region $REGION --filters Name=availability-zone,Values=$az Name=default-for-az,Values=true --query 'Subnets[0].SubnetId' --output text 2>/dev/null)
    [ "$subnet" = None ] && continue
    id=$(aws ec2 run-instances --region $REGION --image-id "$AMI" --instance-type "$type" \
      --subnet-id "$subnet" --security-group-ids "$SG" \
      $market \
      --block-device-mappings 'DeviceName=/dev/sda1,Ebs={VolumeSize=100,VolumeType=gp3,DeleteOnTermination=true}' \
      --user-data "$userdata" --tag-specifications 'ResourceType=instance,Tags=[{Key=Name,Value=sarko-build}]' \
      --query 'Instances[0].InstanceId' --output text 2>/dev/null) || continue
    echo "launched $id ($type, $az)"
    aws ec2 wait instance-running --region $REGION --instance-ids "$id"
    ip=$(aws ec2 describe-instances --region $REGION --instance-ids "$id" --query 'Reservations[0].Instances[0].PublicIpAddress' --output text)
    # Point the sarko-linux alias at the new address.
    sed -i "/^Host sarko-linux\$/,/^Host / s/^\(  HostName \).*/\1$ip/" "$HOME/.ssh/config"
    ssh-keygen -R "$ip" >/dev/null 2>&1 || true
    echo "instance $id at $ip (ssh sarko-linux); next: sed 's/\r\$//' scripts/linux-vm/setup.sh | ssh sarko-linux 'bash -s'"
    exit 0
  done
done
echo "no spot capacity for $TYPES in $ZONES" >&2
exit 1
