import { ContainerLoading } from "@/components/containers/ContainerLoading";

export default function ContainerLoadingPage({ params }: { params: { containerId: string } }) {
  return <ContainerLoading containerId={params.containerId} />;
}
