# Deploy one gateway per database

Start with **Valkey 9.0** for an existing 9.0 estate. For a new deployment prefer 9.1 where the region, tier and commands support it. Check [Memorystore versions](https://docs.cloud.google.com/memorystore/docs/valkey/supported-versions) and [ElastiCache versions](https://docs.aws.amazon.com/AmazonElastiCache/latest/dg/engine-versions.html) before provisioning. Pin the selected version and run the [cloud canary](CI.md) before upgrades. Valkey Bundle modules and managed engines can differ even on the same major version.

Both templates require backend TLS and prefer [hybrid key exchange](TLS.md). Set the mode to `require` only after validating the service. Use a 1 MiB body limit, short header and downstream write deadlines, and explicit rate limits at ingress. Deny public requests to both probe paths. Allow the load balancer's private health checks. Set the drain period above eight seconds. Subscriptions close on shutdown and other in-flight requests have up to eight seconds to finish. Reconnect clients with backoff.

Build a Linux amd64 image from the fork root with Docker Buildx. Sign in to a private ECR or Artifact Registry repository first.

```sh
docker buildx build --platform linux/amd64 -t "$REPOSITORY:$REVISION" --push .
# Set IMAGE to the immutable repository@sha256:... reference printed by the build.
```

Use a **cluster-disabled**, TLS-only Valkey primary. Give each gateway a dedicated database and runtime identity. The gateway only speaks RESP2 and doesn't route slots, follow redirects or read replicas. Require backups, failover and a tested restore process for durable data. Set a connection budget of at least 24 per instance with defaults, plus headroom for rolling updates and orphaned blocking commands. Monitor latency, 429, 502 and 504 rates, backend connections, CPU, memory and eviction.

At the HTTPS edge, disable caching and buffering, cap request sizes and rates and forward the bearer header. Mask subscription paths and redact command bodies and credentials. Restrict probes to infrastructure. Subscriptions need idle timeouts longer than the 15-second heartbeat. Reconnect after rollouts or maximum request duration. Avoid automatic retries of writes after ambiguous failures.

## Cloud Run and Memorystore for Valkey

1. Provision a [cluster-disabled instance](https://docs.cloud.google.com/memorystore/docs/valkey/cluster-mode-enabled-and-disabled) with Private Service Connect, [IAM authentication](https://docs.cloud.google.com/memorystore/docs/valkey/manage-iam-auth) and [in-transit encryption](https://docs.cloud.google.com/memorystore/docs/valkey/manage-in-transit-encryption). Enable Cloud Run, Secret Manager and Artifact Registry. Select a dedicated subnet for [Direct VPC egress](https://docs.cloud.google.com/run/docs/configuring/vpc-direct-vpc). Restrict egress to the PSC primary, DNS and metadata access. Use all-traffic egress with appropriate routing if PSC uses non-private addresses.
2. Export `SERVICE`, `REGION`, `NETWORK`, `SUBNET`, `PRIMARY` (hostname or IP without port), `IMAGE` and `RUNTIME_IDENTITY` (service account email). Grant that account `roles/memorystore.dbConnectionUser` scoped to the instance. On each new connection the gateway gets a short-lived OAuth token from the Cloud Run metadata service.
3. Store the PEM bundle of **all** active server CA chains and a separate 32-byte random token encoded as hex in Secret Manager. Export secret names `CA_SECRET`, `TOKEN_SECRET` and numeric versions `CA_VERSION`, `TOKEN_VERSION`. Grant the service identity Secret Accessor on just these secrets. Verify the primary IP or DNS name is covered by the certificate SAN from a VPC client before deployment. For IPs use `openssl s_client -connect "$PRIMARY:6379" -CAfile ca.pem -verify_ip "$PRIMARY" -verify_return_error </dev/null`. Never disable certificate verification.
4. Render with GNU envsubst and review the output before applying to the selected project.

```sh
envsubst < deploy/cloud-run.yaml > /tmp/valkey-run.yaml
gcloud run services replace /tmp/valkey-run.yaml --region "$REGION"
```

The template limits ingress to [internal and load-balancer traffic](https://docs.cloud.google.com/run/docs/securing/ingress) and disables the default URL. Route the service through a serverless NEG and HTTPS load balancer with Cloud Armor. For IAM-protected services, an authenticated proxy can inject a Google identity token in `X-Serverless-Authorization`, preserving `Authorization` for the SDK. For direct SDK callers, disable the invoker check **only** after verifying ingress restrictions, internal network trust and edge controls. Confirm direct URL access fails, and wrong gateway credentials return 401 via the load balancer.

## ECS Fargate and ElastiCache for Valkey

1. Create a private **node-based** replication group with cluster mode disabled, Multi-AZ failover, encryption at rest and TLS required. Use its [primary endpoint](https://docs.aws.amazon.com/AmazonElastiCache/latest/dg/Endpoints.html). Restrict port 6379 to the task security group. Create a restricted RBAC user for the workload. Allow PING and required application commands, including MULTI and EXEC for transactions. Verify scripting permissions if using adapters.
2. In Secrets Manager store a complete `rediss://user:percent-encoded-password@primary-host:6379` URL and an independent random HTTP token. Export `BACKEND_SECRET_ARN` and `TOKEN_SECRET_ARN`. Grant the task execution role ECR pull, log stream/write and read access to those two secrets, plus decrypt on the appropriate customer-managed key if used. No application task role is needed.
3. Export `IMAGE`, `EXECUTION_ROLE` (ARN), `AWS_REGION` and `LOG_GROUP` (pre-created with retention). Configure private subnets with NAT or VPC endpoints for ECR, S3, Logs and Secrets Manager. Create an HTTPS ALB listener with an IP target group on port 8080 using HTTP GET `/readyz` and success code 200. Only allow ALB traffic to the task port.
4. Export `CLUSTER`, `TARGET_GROUP_ARN`, `SUBNET_A`, `SUBNET_B` and `TASK_SG`. Render the definition, review it and register the revision.

```sh
envsubst < deploy/ecs-task.json > /tmp/valkey-task.json
TASK=$(aws ecs register-task-definition --cli-input-json file:///tmp/valkey-task.json \
  --query taskDefinition.taskDefinitionArn --output text)
aws ecs create-service --cluster "$CLUSTER" --service-name valkey-http \
  --task-definition "$TASK" --desired-count 2 --launch-type FARGATE \
  --network-configuration "awsvpcConfiguration={subnets=[$SUBNET_A,$SUBNET_B],securityGroups=[$TASK_SG],assignPublicIp=DISABLED}" \
  --load-balancers "targetGroupArn=$TARGET_GROUP_ARN,containerName=srh,containerPort=8080"
```

For subsequent revisions use `aws ecs update-service` with the new task definition. Force a new deployment after rotating secrets. Keep the previous image and credentials usable until the new revision passes smoke tests.

## Release gate

Use the [SDK suite](../tests/README.md) on an isolated canary. Exercise ACL failures, failover, credential rotation, certificate renewal and reconnection through the actual edge. Confirm stable latency at peak load. Test required extensions on the exact managed version before enabling them. The templates ship with the optional adapters and administrative commands disabled. These examples are deployment inputs, not evidence of successful live cloud tests.
