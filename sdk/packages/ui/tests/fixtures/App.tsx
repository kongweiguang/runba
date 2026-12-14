// @author kongweiguang
// nsh test 需要一个应用入口作为工程根；具体用例通过 open() 打开各自夹具。
import { mount, Text, View } from "nsh";

/** 夹具工程默认入口，不参与测试断言。 */
function App() {
  return (
    <View class="flex-1 p-4">
      <Text>Runba UI fixtures</Text>
    </View>
  );
}

mount(App);
