/**
 * The root layout registers for push at launch only, so a customer who signs in
 * during this run has to be registered by the sign-in screen.
 */
import { TextInput } from "react-native";

import SignIn from "../../../app/sign-in";
import { registerForPush } from "@/api/push";

// Required, not imported: the package ships no types.
const { act, create } = require("react-test-renderer");

jest.mock("@/api/auth", () => ({
  normalisePhone: (p: string) => p,
  requestOtp: jest.fn(async () => {}),
  verifyOtp: jest.fn(async () => ({ token: "jwt-1", userId: "u" })),
}));
jest.mock("@/api/push", () => ({ registerForPush: jest.fn(async () => true) }));
jest.mock("expo-router", () => ({ useRouter: () => ({ replace: jest.fn() }) }));
jest.mock("react-native-safe-area-context", () => ({ SafeAreaView: "SafeAreaView" }));

it("registers for push once the code is accepted", async () => {
  let screen: any;
  await act(async () => {
    screen = create(<SignIn />);
  });
  const type = (text: string) =>
    act(async () => screen.root.findByType(TextInput).props.onChangeText(text));
  const submit = () =>
    act(async () => screen.root.findAll((n: any) => typeof n.props.onPress === "function")[0].props.onPress());

  await type("09171234567");
  await submit();
  expect(registerForPush).not.toHaveBeenCalled();
  await type("123456");
  await submit();

  expect(registerForPush).toHaveBeenCalledTimes(1);
});
